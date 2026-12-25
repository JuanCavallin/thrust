//! `thrust plan prompt [<draft>] [--request <t>] [--board <id>] [--budget N] [--no-intake]`: the
//! planning brief an agent fills in (spec 7): the request, triage, the rules a plan must meet,
//! the plan file's sections, the planning angles, the architecture map, board state, related
//! tasks, memory hits, intake questions and the exact next commands.
//!
//! Everything another session or the repo wrote (the request, the map, board and task titles,
//! memory paths, decision questions from a draft) prints only inside the untrusted block; the
//! rules, ids, statuses and counts stay outside. Intake questions are for an interactive planner:
//! never for a worker (`--session` holds a task on another session's board) or a headless run
//! (`THRUST_HEADLESS=1`), and not with `--no-intake`.
//!
//! An optional draft plan (`plan prompt draft.json`) re-triages from the draft's scopes and
//! estimates and asks its Ask-verdict decisions; without one, triage reads the request.

use std::collections::BTreeSet;

use thrust_core::archmap::{self, ArchMap};
use thrust_core::clarify::{self, Asker, ClarifyCtx, Depth, Question};
use thrust_core::plan::PlanFile;
use thrust_core::related::{RelatedQuery, related_tokens};
use thrust_core::scope::{Scope, overlaps, to_repo_path};
use thrust_core::sim::estimate::{self as est, Priors, TaskFacts};

use crate::cli::map::DEFAULT_BUDGET;
use crate::cli::*;
use crate::service::calibrate::{RepoFacts, plan_estimates};
use crate::service::structure::prompt as structure;
use crate::service::{MemoryStatus, Role};

/// Likely files listed in the brief at most.
const MAX_LIKELY: usize = 20;
/// Intake questions at most (spec 5).
const MAX_QUESTIONS: usize = 5;
/// Memory hits listed at most.
const MAX_MEMORY: usize = 8;
/// Open boards listed at most.
const MAX_BOARDS: usize = 10;
/// The longest request kept in the brief, in characters: some pages of requirements, since the
/// planner cannot plan a part that was cut off.
const REQUEST_CAP: usize = 40_000;

/// The rules every plan meets. The first is the one the others serve.
pub(in crate::cli) const RULES: [&str; 12] = [
    "One agent is the default, and a board must beat it. `plan route` simulates one session \
     against 1 to N workers (each task costs a session spin-up, its own context's tokens and a \
     turn in the serial merge queue, calibrated from the repo's runs). Split at independently \
     verifiable boundaries. Record actual prerequisites only. A single-session route collapses \
     the graph by default. Use `plan apply --keep-tasks` to preserve it for session limits or \
     adaptive routing. Use `run --workers 1` to serialize it.",
    "Contracts first, with exact interfaces. Every type, schema, trait, endpoint, command shape \
     or file format that two tasks share is written by a wave-0 task (no dependencies) whose \
     `interfaces.produces` lists the exact signatures, e.g. `pub fn route(input: \
     &RouteInput<'_>) -> Result<RouteReport, SimError>`. Each consumer copies those strings \
     verbatim into `interfaces.consumes`. No task invents an interface another task relies on. \
     Shared items go in `interfaces.spec` (`kind`, `name`, `at` the file it lives in, `sig`, \
     `implementer` the task key): the scaffold creates them as stubs before any task starts. Write every type in `sig` \
     by its full path. A consumer still lists its implementer in `dependsOnKeys`: once the \
     stubs land, the board frees a `compile` consume (the default) from it and keeps an \
     `interfaces.needs` `behavior` one (its tests run the producer's code). The scaffold \
     lints (SPEC_INVALID, SPEC_INCOMPLETE, SPEC_UNOWNED, STUB_MULTI_OWNER, STUB_UNOWNED, \
     CONTRACT_UNIMPLEMENTED, SCAFFOLD_TOO_BIG, FOUNDATION_CHAIN) must pass.",
    "Every criterion names a runnable test. `criteria[].test` is a command or test file that \
     fails before the work and passes after (`cargo test -p <crate> --test <file>`, `npm test \
     -- <path>`). Use `\"test\": null` with `\"manual\": true` only when no command can check \
     it. Every task has at least one criterion.",
    "Acceptance in EARS. Write each requirement as `WHEN <trigger> THE SYSTEM SHALL <response>` \
     (or `WHILE <state>`, `IF <condition> THEN`, `WHERE <feature>`, or plain `THE SYSTEM \
     SHALL` for behavior that always holds). Each criterion checks one requirement; acceptance \
     says what done means in evidence (tests, git), never in an agent's words.",
    "Requirements and covers. Top-level `requirements: [{\"id\": \"R1\", \"text\": ...}]`; each \
     task lists the ids it meets in `covers`. Every requirement is covered (lint UNCOVERED) and \
     every task covers one (lint ORPHAN).",
    "Decide, do not ask. Record each open choice in `decisions` with `options`, a `default`, \
     `touches` (repo paths), `reversible` and `blocks` (task keys), and plan with the default. \
     Ask only the intake questions below, before drafting; later choices go through `decision \
     raise`, which decides by code whether anyone is asked.",
    "Estimates. Give each task `estimate: {\"low\", \"mode\", \"high\"}` in minutes of agent \
     work. A mode under 5 is too small (merge it), over 120 too large (split it by criterion, \
     contract or layer); the whole plan stays under 8 hours. Every mode also stays within the \
     runner's per-session cap (preflight EstimateOverSession): a task planned at 55 minutes \
     under a 30 minute cap sat blocked for 79. `effort` tracks tokens: in thrust's history \
     `low` used about 0.15M, `medium` 3.2M and `high` 8.8M (median, 11 tasks).",
    "A fast check. Set `verify` (the full test command) and a fast `check` argv the merge gate \
     runs first, e.g. [\"cargo\", \"check\"] (preflight NoFastCheck when they are missing).",
    "Narrow, disjoint write scopes. `writeScope` lists forward-slash globs for exactly the files \
     the task writes, its tests included; start from the map's modules. A glob without a `/` \
     matches that name in every directory, so a root-level file is written `./README.md`. A \
     package manifest or lockfile (`Cargo.toml`, `package.json`, `go.mod`) is never granted by a \
     wildcard: name each one by its full path in the task that writes it. Tasks \
     that can run at the same time never overlap; tasks whose scopes overlap or whose files change together \
     (coupling 40 or more) get a dependency.",
    "Deferred `expand` only for a large node whose breakdown depends on work that has not \
     landed: `\"expand\": {\"mode\": \"deferred\", \"reason\": ...}`. Its holder plans the \
     children with `plan subplan` once its dependencies land. Plan everything else now.",
    "Existing work first. Do not plan again what a related task below already covers: depend \
     on it, or revise it under its own key (pending tasks only). `plan apply` adds to a related \
     open board before it creates a new one.",
    "Global constraints and review focus. Put the rules every task obeys in `constraints`, then \
     the 3 to 5 riskiest edge cases a reviewer must check, each naming the criterion that tests \
     it, as `constraints` entries starting `review:`.",
];

/// What `--allow-overlap` puts in place of the end of the write-scope rule.
const ORDER_OVERLAPS: &str = "Tasks \
     that can run at the same time never overlap; tasks whose scopes overlap or whose files change together \
     (coupling 40 or more) get a dependency.";
const ALLOW_OVERLAPS: &str = "Scopes \
     may overlap: each task works in its own worktree and the merge step combines their edits, so \
     two tasks writing the same files is no reason for a dependency. Add one only when a task \
     cannot be written or tested until another task's code works. Split by behavior, never give \
     two tasks the same behavior, and keep edits to shared files small.";

/// [`RULES`], or with `allow_overlap` the same rules without ordering tasks by shared files.
fn rules(allow_overlap: bool) -> Vec<String> {
    let swap = |r: &str| match allow_overlap {
        true => r
            .replace("Narrow, disjoint write scopes.", "Narrow write scopes.")
            .replace(ORDER_OVERLAPS, ALLOW_OVERLAPS),
        false => r.to_owned(),
    };
    RULES.iter().map(|r| swap(r)).collect()
}

/// The plan file's sections, as the brief lists them.
pub(in crate::cli) const SECTIONS: [&str; 6] = [
    "`request`: the request in one paragraph: the goal and what is true when it is done.",
    "`requirements`: EARS requirements with ids (R1, R2, ...).",
    "`constraints`: the global constraints, then the `review:` focus items.",
    "`decisions`: each open choice as {`id`, `question`, `options`, `default`, `touches`, \
     `reversible`, `blocks`}.",
    "`tasks[]`: `key`, `title`, `acceptance`, `writeScope`, `dependsOnKeys`, `workflowId` \
     (\"default\"), `criteria` [{`id`, `text`, `test`}], `covers`, `interfaces` {`consumes`, \
     `produces`, `spec` [{`kind` (\"fn\"|\"type\"|\"trait\"|\"cliCommand\"|\"httpRoute\"), \
     `name`, `sig`}], `needs` (object `{\"<sig>\": \"compile\"|\"behavior\"}`)}, `estimate` {`low`, `mode`, `high`}, and `expand` only for a deferred node. At \
     most 32 tasks, no dependency cycles.",
    "`verify` (optional): the board's verify command as an argv array, e.g. [\"cargo\", \"test\"]; \
     `check` (optional) a fast argv the merge gate runs first.",
];

/// The planning angles: guidance for drafting, not steps.
pub(in crate::cli) const ANGLES: [(&str, &str); 3] = [
    (
        "contracts-first",
        "Find the interfaces the work shares (the map's contracts, the request's commands, types \
         and formats) and land them first with exact signatures, so every later task builds \
         against fixed types.",
    ),
    (
        "risk-first",
        "Put the riskiest unknown (an unproven library, a migration, a hot file from the map's \
         hotspots) in the earliest task, with a criterion that proves or kills it while a \
         failure is cheap.",
    ),
    (
        "minimal",
        "The fewest tasks and files that meet every requirement: no speculative abstractions, \
         no task that only moves code, one task unless the route shows a board is faster.",
    ),
];

const FAST_MEANING: &str = "Fast lane: one module, no contract, under an hour. Write a short \
     plan (usually one task with its criteria), skip requirements beyond one or two, and check \
     it with `plan route`.";
const FULL_MEANING: &str = "Full: several modules, a contract, an hour or more, or a request \
     too vague to tell. Write every section and weigh all three planning angles.";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TriageOut {
    depth: Depth,
    /// `draft` (from the draft plan) or `request` (from the request text).
    basis: &'static str,
    modules_touched: u32,
    contracts_touched: u32,
    /// `null` when the request names nothing to estimate from.
    est_total_min: Option<f64>,
    meaning: &'static str,
}

#[derive(Serialize)]
struct AngleOut {
    name: &'static str,
    guidance: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MapOut {
    available: bool,
    budget: usize,
    markdown: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LikelyOut {
    path: String,
    why: &'static str,
    tests: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BoardOut {
    id: String,
    title: String,
    status: &'static str,
    counts: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_task_id: Option<String>,
    depth: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RelatedOut {
    board_id: String,
    task_id: String,
    key: String,
    title: String,
    status: &'static str,
    strength: thrust_core::related::Strength,
    score: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MemoryOut {
    id: String,
    kind: &'static str,
    paths: Vec<String>,
}

/// `plan prompt --json`; `brief` is the text form.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PromptOut {
    request: Option<String>,
    asker: Asker,
    triage: TriageOut,
    rules: Vec<String>,
    sections: &'static [&'static str],
    angles: Vec<AngleOut>,
    arch_map: MapOut,
    /// Files the request likely changes, from names and similar past landings.
    likely: Vec<LikelyOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    structure: Option<String>,
    boards: Vec<BoardOut>,
    related: Vec<RelatedOut>,
    memory: Vec<MemoryOut>,
    /// Similar past tasks of the request's kind (`thrust plan recall`), record only.
    recall: Vec<thrust_core::recall::RecallCard>,
    /// `null` when skipped; see `intakeSkipped`.
    intake: Option<Vec<Question>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    intake_skipped: Option<&'static str>,
    next: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    planner_draft: Option<serde_json::Value>,
    brief: String,
}

impl Cx {
    pub(in crate::cli) fn plan_prompt(&self, e: &Emit) -> Out {
        let budget = match self.a.value("budget") {
            None => DEFAULT_BUDGET,
            Some(s) => s
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| usage("--budget must be a positive number of characters"))?,
        };
        let draft = match self.a.pos.get(2).filter(|p| !p.is_empty()) {
            Some(p) => Some(load_plan(&resolve(&self.cwd, p))?),
            None => None,
        };
        let request = self
            .a
            .value("request")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| draft.as_ref().and_then(|d| d.request.clone()));
        let request_text = request.clone().unwrap_or_default();
        let session = self.a.nonempty("session");
        let repo = self.repo()?.cloned();
        let fold = self.fold_case();
        // Outside a repository there is no map, board or memory to read; the DB is only
        // opened (and so created) when there is something to read from it.
        let svc = if repo.is_some() || db_path().exists() || self.a.nonempty("board").is_some() {
            Some(self.svc()?)
        } else {
            None
        };

        let asker = if std::env::var("THRUST_HEADLESS").is_ok_and(|v| v == "1") {
            Asker::Headless
        } else {
            match (&svc, session) {
                (Some(s), Some(sid)) => {
                    let key = repo.as_ref().map(|r| r.key.as_str());
                    match s.role_of(sid, key)?.role {
                        Role::Worker => Asker::Worker,
                        Role::Planner => Asker::Planner,
                    }
                }
                _ => Asker::Planner,
            }
        };

        let (map, map_error) = match (&repo, &svc) {
            (Some(r), Some(s)) => match s.arch_map(&r.toplevel, false) {
                Ok(m) => (Some(m), None),
                Err(err) => (None, Some(err.message)),
            },
            _ => (None, Some("not inside a git repository".to_owned())),
        };
        let facts = RepoFacts::from_map(map.as_ref());
        let priors = match (&repo, &svc) {
            (Some(r), Some(s)) => s.calibrate_priors(&r.key)?,
            _ => Priors::default(),
        };
        let triage = triage_of(
            &request_text,
            draft.as_ref(),
            map.as_ref(),
            &facts,
            &priors,
            fold,
        );
        // History is read only when there is a map to rank against.
        let likely: Vec<LikelyOut> = match (&map, &repo, &svc) {
            (Some(m), Some(r), Some(s)) if !request_text.trim().is_empty() => {
                let history = s.landing_history(&r.toplevel).unwrap_or_default();
                archmap::likely::likely_files(m, &request_text, &history, MAX_LIKELY)
                    .into_iter()
                    .map(|l| LikelyOut {
                        tests: m.tests_for.get(&l.path).cloned().unwrap_or_default(),
                        path: l.path,
                        why: l.why.label(),
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        let (structure, guided) = repo.as_ref().map_or((None, false), |r| {
            let paths: Vec<String> = likely.iter().map(|l| l.path.clone()).collect();
            structure::for_planner(&r.toplevel, map.as_ref(), &paths)
        });
        let arch_map = MapOut {
            available: map.is_some(),
            budget,
            markdown: map
                .as_ref()
                .map(|m| archmap::render_markdown(m, budget))
                .unwrap_or_default(),
            error: map_error,
        };

        // Board state and related work: the named board, else the repo's open boards.
        let views: Vec<BoardView> = match (&svc, self.a.nonempty("board"), &repo) {
            (Some(s), Some(id), _) => vec![s.show(&s.resolve_board("", Some(id))?.id)?],
            (Some(s), None, Some(r)) => s.open_boards(&r.key)?,
            _ => Vec::new(),
        };
        let mut boards = Vec::new();
        let mut related = Vec::new();
        let draft_scopes: Vec<String> = draft
            .iter()
            .flat_map(|d| d.tasks.iter().flat_map(|t| t.write_scope.iter().cloned()))
            .collect();
        if let Some(s) = &svc {
            for v in views.iter().take(MAX_BOARDS) {
                let nest = s.nesting(&v.board.id)?;
                boards.push(BoardOut {
                    id: v.board.id.clone(),
                    title: v.board.title.clone(),
                    status: v.board.status.as_str(),
                    counts: output::counts_line(&v.counts),
                    parent_task_id: nest.parent_task_id,
                    depth: nest.depth,
                });
                if request_text.is_empty() && draft_scopes.is_empty() {
                    continue;
                }
                let hits = s.related(
                    &v.board.id,
                    &RelatedQuery {
                        text: Some(request_text.clone()).filter(|t| !t.is_empty()),
                        paths: draft_scopes.clone(),
                        ..Default::default()
                    },
                )?;
                for h in hits {
                    if let Some(t) = v.tasks.iter().find(|t| t.id == h.task_id) {
                        related.push(RelatedOut {
                            board_id: v.board.id.clone(),
                            task_id: t.id.clone(),
                            key: t.key.clone(),
                            title: t.title.clone(),
                            status: t.status.as_str(),
                            strength: h.strength,
                            score: h.score,
                        });
                    }
                }
            }
        }

        // Memory: ids, kinds and cited paths only; `memory show <id>` has the body.
        let memory = match (&svc, &repo) {
            (Some(s), Some(r)) => {
                let mut scopes = draft_scopes.clone();
                for h in &related {
                    if let Some(v) = views.iter().find(|v| v.board.id == h.board_id)
                        && let Some(t) = v.tasks.iter().find(|t| t.id == h.task_id)
                    {
                        scopes.extend(t.write_scope.iter().cloned());
                    }
                }
                let items = s.memory_list(&r.key, Some(MemoryStatus::Active), None)?;
                memory_hits(&request_text, &scopes, items, fold)
            }
            _ => Vec::new(),
        };

        // Similar past work: the request and the draft's scopes against the repo's outcomes.
        let recall = match (&svc, &repo) {
            (Some(s), Some(r)) if !request_text.is_empty() || !draft_scopes.is_empty() => {
                let text = format!("{request_text} {}", draft_scopes.join(" "));
                let kind = thrust_core::recall::kind_of("", &request_text);
                crate::service::recall::recall(
                    s,
                    &r.key,
                    &text,
                    Some(kind),
                    crate::service::recall::MAX_CARDS,
                )?
            }
            _ => Vec::new(),
        };

        let (intake, intake_skipped) = match asker {
            Asker::Worker => (None, Some("worker")),
            Asker::Headless => (None, Some("headless")),
            Asker::Planner if self.a.has("no-intake") => (None, Some("--no-intake")),
            Asker::Planner => {
                let gaps = clarify::coverage_gaps(&request_text, draft.as_ref());
                let criticality = std::collections::BTreeMap::new();
                let ctx = ClarifyCtx {
                    asker: Asker::Planner,
                    contracts: &facts.contract_files,
                    criticality: &criticality,
                };
                let decisions: Vec<_> = draft
                    .iter()
                    .flat_map(|d| d.decisions.iter().flatten())
                    .map(|d| (d.clone(), clarify::classify(d, &ctx)))
                    .collect();
                (
                    Some(clarify::intake_questions(&gaps, &decisions, MAX_QUESTIONS)),
                    None,
                )
            }
        };

        let next = next_commands(asker, session);
        let mut out = PromptOut {
            request: request.map(|r| output::slice_utf16(&r, REQUEST_CAP).to_owned()),
            asker,
            triage,
            rules: rules(self.a.has("allow-overlap")),
            sections: &SECTIONS,
            angles: ANGLES
                .iter()
                .map(|&(name, guidance)| AngleOut {
                    name,
                    guidance: match name {
                        "minimal" if guided => structure::MINIMAL_ANGLE,
                        _ => guidance,
                    },
                })
                .collect(),
            arch_map,
            likely,
            structure,
            boards,
            related,
            memory,
            recall,
            intake,
            intake_skipped,
            next,
            planner_draft: None,
            brief: String::new(),
        };
        out.brief = render(&out);
        if let Some(path) = std::env::var_os("THRUST_PLANNER_PROMPT_FILE").filter(|p| !p.is_empty())
            && let Ok(instructions) = std::fs::read_to_string(self.cwd.join(path))
            && !instructions.trim().is_empty()
        {
            out.brief = format!("{}\n\n{}", instructions.trim(), out.brief);
        }
        if out.request.is_some() {
            out.planner_draft = super::sidecar::draft(&out.brief, self.fold_case());
        }
        e.ok(&out, || {
            let mut brief = out.brief.clone();
            if let Some(draft) = &out.planner_draft {
                let text = serde_json::to_string_pretty(draft).expect("draft serializes");
                brief.push_str("\n\nSidecar draft:\n");
                brief.push_str(&untrusted(&[text], output::Cap::ALL));
            }
            brief
        })
    }
}

/// The exact commands after drafting. A worker's plan for its own task goes to `plan apply`
/// too (it picks the child board), or to `plan subplan` for a deferred task.
fn next_commands(asker: Asker, session: Option<&str>) -> Vec<String> {
    let s = session
        .map(|s| format!(" --session {}", quote(s)))
        .unwrap_or_default();
    let mut v = vec![
        format!("thrust plan repair <plan.json> --write{s}"),
        format!("thrust plan check <plan.json>{s}"),
        format!("thrust plan lint <plan.json>{s}"),
        format!("thrust plan route <plan.json>{s}"),
        format!("thrust plan apply <plan.json>{s}"),
        format!("thrust plan apply <plan.json> --yes{s}"),
    ];
    if asker != Asker::Planner {
        v.push(format!("thrust plan subplan <taskId> <plan.json>{s}"));
    }
    v
}

/// A word as a command line shows it: double-quoted when it holds a space or a quote.
pub(in crate::cli) fn quote(w: &str) -> String {
    if !w.is_empty() && !w.chars().any(|c| c.is_whitespace() || c == '"') {
        return w.to_owned();
    }
    format!("\"{}\"", w.replace('"', "\\\""))
}

/// Triage from the draft's scopes and estimates, else from what the request names: modules (by
/// root path or name), repo files and contract files. A request that names nothing is Full.
fn triage_of(
    request: &str,
    draft: Option<&PlanFile>,
    map: Option<&ArchMap>,
    facts: &RepoFacts,
    priors: &Priors,
    fold: bool,
) -> TriageOut {
    let modules: Vec<(String, Option<Scope>)> = map
        .map(archmap::suggest_scopes)
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.module, Scope::parse(&s.globs, fold).ok()))
        .collect();
    let (basis, touched, contracts, est_total) = match draft {
        Some(p) => {
            let globs: Vec<&str> = p
                .tasks
                .iter()
                .flat_map(|t| t.write_scope.iter().map(String::as_str))
                .collect();
            let scope = Scope::parse(&globs, fold).ok();
            let touched = modules
                .iter()
                .filter(|(_, m)| matches!((&scope, m), (Some(a), Some(b)) if overlaps(a, b)))
                .count();
            let contracts = facts
                .contract_files
                .iter()
                .filter(|c| {
                    scope
                        .as_ref()
                        .is_some_and(|s| to_repo_path(c).is_ok_and(|rp| s.matches(&rp)))
                })
                .count();
            let total: f64 = plan_estimates(p, priors).values().map(|e| e.est.mode).sum();
            ("draft", touched, contracts, Some(total))
        }
        None => {
            let lower = request.to_lowercase();
            let mut named: BTreeSet<&str> = BTreeSet::new();
            if let Some(m) = map {
                for module in &m.modules {
                    if (!module.root.is_empty() && mentions(&lower, &module.root.to_lowercase()))
                        || mentions(&lower, &module.name.to_lowercase())
                    {
                        named.insert(module.name.as_str());
                    }
                }
                for f in &m.files {
                    if !mentions(&lower, &f.path.to_lowercase()) {
                        continue;
                    }
                    let Ok(rp) = to_repo_path(&f.path) else {
                        continue;
                    };
                    if let Some((name, _)) = modules
                        .iter()
                        .find(|(_, s)| s.as_ref().is_some_and(|s| s.matches(&rp)))
                    {
                        named.insert(name.as_str());
                    }
                }
            }
            let contracts = facts
                .contract_files
                .iter()
                .filter(|c| mentions(&lower, &c.to_lowercase()))
                .count();
            let one = est::estimate(
                &TaskFacts {
                    criteria: 1,
                    scope_files: 1,
                    lang: archmap::Lang::Other,
                },
                priors,
            )
            .mode;
            let total = (!named.is_empty()).then_some(one * named.len() as f64);
            ("request", named.len(), contracts, total)
        }
    };
    let modules_touched = u32::try_from(touched).unwrap_or(u32::MAX);
    let contracts_touched = u32::try_from(contracts).unwrap_or(u32::MAX);
    let depth = clarify::triage(
        modules_touched,
        contracts_touched,
        est_total.unwrap_or(f64::INFINITY),
    );
    TriageOut {
        depth,
        basis,
        modules_touched,
        contracts_touched,
        est_total_min: est_total,
        meaning: match depth {
            Depth::Fast => FAST_MEANING,
            Depth::Full => FULL_MEANING,
        },
    }
}

/// `needle` occurs in `hay` as a whole name: not inside a longer word or path segment.
fn mentions(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    hay.match_indices(needle).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + needle.len()..].chars().next();
        !before.is_some_and(part) && !after.is_some_and(part)
    })
}

/// Active memory items that cite a path in `scopes` or share at least two words with the
/// request: scope hits first, then shared words, reinforcement and id.
fn memory_hits(
    request: &str,
    scopes: &[String],
    items: Vec<crate::service::MemoryItem>,
    fold: bool,
) -> Vec<MemoryOut> {
    let scope = Scope::parse(scopes, fold)
        .ok()
        .filter(|_| !scopes.is_empty());
    let words = related_tokens(request);
    let mut ranked: Vec<(bool, usize, i64, crate::service::MemoryItem)> = items
        .into_iter()
        .filter_map(|i| {
            let in_scope = scope.as_ref().is_some_and(|s| {
                i.paths
                    .iter()
                    .any(|p| to_repo_path(p).is_ok_and(|rp| s.matches(&rp)))
            });
            let mine = related_tokens(&format!("{} {}", i.title, i.paths.join(" ")));
            let shared = words.intersection(&mine).count();
            (in_scope || shared >= 2).then_some((in_scope, shared, i.reinforced, i))
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(b.2.cmp(&a.2))
            .then(a.3.id.cmp(&b.3.id))
    });
    ranked
        .into_iter()
        .take(MAX_MEMORY)
        .map(|(_, _, _, i)| MemoryOut {
            id: i.id,
            kind: i.kind.as_str(),
            paths: i.paths,
        })
        .collect()
}

/// Untrusted lines: one item per line of `text`, blank lines dropped.
fn block_lines(text: &str, cap: Cap) -> String {
    let items: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    untrusted(&items, cap)
}

/// The brief as markdown. Repo and session text only inside the untrusted blocks.
fn render(o: &PromptOut) -> String {
    let mut s: Vec<String> = vec![
        "# Planning brief".to_owned(),
        String::new(),
        "Draft a plan file (JSON) that meets every rule below, then run the commands at the end \
         until the plan is clean. The plan decides; this brief only informs."
            .to_owned(),
        String::new(),
        "## Request".to_owned(),
    ];
    match &o.request {
        Some(r) => s.push(untrusted(
            std::slice::from_ref(r),
            Cap {
                item: REQUEST_CAP,
                max_items: 1,
            },
        )),
        None => s.push("(none given: pass --request <text>)".to_owned()),
    }

    let t = &o.triage;
    s.push(String::new());
    s.push(format!(
        "## Triage: {}",
        match t.depth {
            Depth::Fast => "fast",
            Depth::Full => "full",
        }
    ));
    s.push(t.meaning.to_owned());
    let count = |n: u32, what: &str| {
        if n == 1 {
            format!("1 {what}")
        } else {
            format!("{n} {what}s")
        }
    };
    s.push(format!(
        "From the {}: {}, {}, estimated total {}.{}",
        t.basis,
        count(t.modules_touched, "module"),
        count(t.contracts_touched, "contract file"),
        t.est_total_min
            .map_or_else(|| "unknown".to_owned(), |m| format!("{m:.0} min")),
        if t.basis == "request" {
            " Re-triage a draft with `thrust plan prompt <plan.json>`."
        } else {
            ""
        }
    ));

    s.push(String::new());
    s.push("## Rules".to_owned());
    s.extend(
        o.rules
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{}. {r}", i + 1)),
    );

    s.push(String::new());
    s.push("## Plan file sections".to_owned());
    s.extend(o.sections.iter().map(|x| format!("- {x}")));

    s.push(String::new());
    s.push("## Planning angles (guidance)".to_owned());
    s.push(
        "Consider the plan from each angle; keep the smallest plan that still lands contracts \
         first and retires the biggest risk early."
            .to_owned(),
    );
    s.extend(
        o.angles
            .iter()
            .map(|a| format!("- {}: {}", a.name, a.guidance)),
    );

    s.push(String::new());
    s.push(format!(
        "## Architecture map (budget {} characters)",
        o.arch_map.budget
    ));
    if o.arch_map.available {
        s.push(
            "Module scopes, contracts, hotspots, couplings and the test for each file; use them \
             for write scopes, wave-0 contracts and dependencies."
                .to_owned(),
        );
        s.push(block_lines(&o.arch_map.markdown, Cap::ALL));
    } else {
        s.push(format!(
            "Unavailable: {}",
            output::clean(o.arch_map.error.as_deref().unwrap_or("no map"), 300)
        ));
    }

    if !o.likely.is_empty() {
        s.push(String::new());
        s.push("## Likely files".to_owned());
        s.push(
            "Ranked from the request's words (file names and exported names) and from the files \
             similar past landings changed. A starting point for write scopes, not a scope: \
             confirm each before you plan it."
                .to_owned(),
        );
        let lines: Vec<String> = o
            .likely
            .iter()
            .map(|l| {
                let tests = if l.tests.is_empty() {
                    String::new()
                } else {
                    format!("; tests {}", l.tests.join(", "))
                };
                format!("{} ({}{tests})", l.path, l.why)
            })
            .collect();
        s.push(untrusted(&lines, Cap::ALL));
    }

    if let Some(structure) = &o.structure {
        s.push(String::new());
        s.push(structure.clone());
    }

    s.push(String::new());
    s.push("## Board state".to_owned());
    if o.boards.is_empty() {
        s.push("No open board in this repository.".to_owned());
    } else {
        s.extend(o.boards.iter().map(|b| {
            let parent = b
                .parent_task_id
                .as_deref()
                .map(|p| format!("  child of task {p}, depth {}", b.depth))
                .unwrap_or_default();
            format!("{}  {}  {}{parent}", b.id, b.status, b.counts)
        }));
        let titles: Vec<String> = o
            .boards
            .iter()
            .map(|b| format!("{}: {}", b.id, b.title))
            .collect();
        s.push(untrusted(&titles, Cap::ALL));
    }

    s.push(String::new());
    s.push("## Related tasks".to_owned());
    if o.related.is_empty() {
        s.push("None found on the open boards.".to_owned());
    } else {
        s.push(
            "Existing work the request touches: depend on it or revise it; do not plan it again."
                .to_owned(),
        );
        s.extend(o.related.iter().map(|r| {
            format!(
                "{}  {}  {} {:.2}  (board {})",
                r.task_id,
                r.status,
                match r.strength {
                    thrust_core::related::Strength::Strong => "strong",
                    thrust_core::related::Strength::Weak => "weak",
                },
                r.score,
                r.board_id
            )
        }));
        let titles: Vec<String> = o
            .related
            .iter()
            .map(|r| format!("{} ({}): {}", r.task_id, r.key, r.title))
            .collect();
        s.push(untrusted(&titles, Cap::ALL));
    }

    s.push(String::new());
    s.push("## Memory".to_owned());
    if o.memory.is_empty() {
        s.push("No repo memory matches.".to_owned());
    } else {
        s.push("Read the ones that apply with `thrust memory show <id>`.".to_owned());
        s.extend(o.memory.iter().map(|m| format!("{}  {}", m.id, m.kind)));
        let paths: Vec<String> = o
            .memory
            .iter()
            .map(|m| format!("{}: {}", m.id, m.paths.join(", ")))
            .collect();
        s.push(untrusted(&paths, Cap::ALL));
    }

    let recall = crate::cli::failures::recall_brief(&o.recall);
    if !recall.is_empty() {
        s.push(String::new());
        s.push(recall);
    }

    s.push(String::new());
    match (&o.intake, o.intake_skipped) {
        (Some(qs), _) if !qs.is_empty() => {
            s.push("## Intake questions".to_owned());
            s.push(
                "Ask the person these before drafting, in one message; skip any the request \
                 already answers. Record each answer, or the default, in the plan."
                    .to_owned(),
            );
            let mut asked = Vec::new();
            for (i, q) in qs.iter().enumerate() {
                let default = q
                    .default
                    .as_deref()
                    .map(|d| format!(" (default: {d})"))
                    .unwrap_or_default();
                if q.topic.is_some() {
                    s.push(format!("{}. {}{default}", i + 1, q.text));
                } else {
                    // A draft's decision: its question and options are plan text.
                    s.push(format!("{}. decision {} (below)", i + 1, q.id));
                    asked.push(format!("{}: {}{default}", q.id, q.text));
                }
            }
            if !asked.is_empty() {
                s.push(untrusted(&asked, Cap::ALL));
            }
        }
        (Some(_), _) => {
            s.push("## Intake questions".to_owned());
            s.push("None: the request covers the checklist.".to_owned());
        }
        (None, why) => {
            s.push("## Intake".to_owned());
            s.push(format!(
                "Skipped ({}): ask nothing; record every open choice as a decision with a \
                 default.",
                why.unwrap_or("not asked")
            ));
        }
    }

    s.push(String::new());
    s.push("## Next commands".to_owned());
    s.push(
        "Write the plan to a file, then run these in order until repair, check and lint are \
         clean; read the route before applying. `plan apply` prints its target (add to a \
         related board, replan, child board or new board) and the exact commands; `--yes` runs \
         them."
            .to_owned(),
    );
    s.extend(o.next.iter().map(|c| format!("  {c}")));
    s.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_overlap_changes_only_the_write_scope_rule() {
        assert_eq!(rules(false), RULES);
        let changed: Vec<String> = rules(true)
            .into_iter()
            .zip(RULES)
            .filter(|(new, old)| new != old)
            .map(|(new, _)| new)
            .collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
        assert!(changed[0].starts_with("Narrow write scopes."));
        assert!(changed[0].contains("no reason for a dependency"));
        assert!(!changed[0].contains("never overlap"), "{}", changed[0]);
    }

    #[test]
    fn mentions_needs_whole_names() {
        assert!(mentions(
            "change crates/thrust/src/x.rs now",
            "crates/thrust"
        ));
        assert!(!mentions("change crates/thrust-core now", "crates/thrust"));
        assert!(mentions("the store module", "store"));
        assert!(!mentions("restore it", "store"));
        assert!(!mentions("anything", ""));
    }

    #[test]
    fn quote_wraps_spaces_and_quotes() {
        assert_eq!(quote("a.json"), "a.json");
        assert_eq!(quote("C:\\Local Dev\\a.json"), "\"C:\\Local Dev\\a.json\"");
        assert_eq!(quote("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(quote(""), "\"\"");
    }

    #[test]
    fn triage_without_a_map_or_names_is_full() {
        let t = triage_of(
            "build a web app",
            None,
            None,
            &RepoFacts::default(),
            &Priors::default(),
            false,
        );
        assert_eq!(t.depth, Depth::Full);
        assert_eq!(t.est_total_min, None);
    }

    #[test]
    fn triage_of_a_small_draft_is_fast() {
        let p = thrust_core::plan::parse_plan_file(
            r#"[{"key":"a","title":"A","acceptance":"x","writeScope":["src/a.rs"],
                 "dependsOnKeys":[],"workflowId":"default","estimate":{"low":5,"mode":10,"high":20}}]"#,
        )
        .unwrap();
        let t = triage_of(
            "",
            Some(&p),
            None,
            &RepoFacts::default(),
            &Priors::default(),
            false,
        );
        assert_eq!(t.depth, Depth::Fast);
        assert_eq!(t.basis, "draft");
        assert_eq!(t.est_total_min, Some(10.0));
    }
}
