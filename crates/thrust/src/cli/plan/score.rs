//! `thrust plan score --plan <plan.json> --diff-files <file|-> [--json]`: a plan's write scopes
//! scored against the files a real landing changed (Tier 1 planner replay, docs/eval.md).
//!
//! `--diff-files` is one repo-relative path per line (`git diff --name-only <base> <merge>`), or
//! NUL-separated (`-z`); `-` reads stdin. The plan must pass `plan check`. Contract and hot
//! files, and the tree precision is measured over, come from the architecture map of the repo
//! at the current directory, so run it in a checkout of the landing's base commit; without a
//! repository only recall, spillover and collisions are scored. Output is deterministic and
//! never changes the plan. Task keys and paths come from the plan and the diff, so the text form
//! prints them only inside the untrusted block; the counts stay outside.

use std::io::Read;

use thrust_core::plan::check_plan;
use thrust_core::planscore::{self, BarrierKind, PrecisionBasis, ReplayFacts, ReplayScore};

use crate::cli::*;
use crate::service::calibrate::RepoFacts;

/// `plan score --json`: the replay score and whether a map informed it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScoreOut {
    /// An architecture map gave contracts, hot files and the tree.
    arch_map: bool,
    #[serde(flatten)]
    score: ReplayScore,
}

impl Cx {
    pub(in crate::cli) fn plan_score(&self, e: &Emit) -> Out {
        if self.a.has("reward") || self.a.has("export-facts") {
            return self.plan_reward(e);
        }
        if ["facts", "mode", "batch"]
            .iter()
            .any(|name| self.a.nonempty(name).is_some())
        {
            return Err(usage("--facts, --mode and --batch require --reward"));
        }
        let plan_file = self
            .a
            .nonempty("plan")
            .or_else(|| {
                self.a
                    .pos
                    .get(2)
                    .map(String::as_str)
                    .filter(|p| !p.is_empty())
            })
            .ok_or_else(|| usage("missing plan file: --plan <plan.json>"))?;
        let diff = self
            .a
            .nonempty("diff-files")
            .ok_or_else(|| usage("missing --diff-files <file|->"))?;
        let plan = load_plan(&resolve(&self.cwd, plan_file))?;
        let check = check_plan(&plan.tasks, self.fold_case());
        if !check.ok {
            return Err(CliError::Board(BoardError {
                code: Code::Invalid,
                message: "invalid plan: run plan repair, then plan check".to_owned(),
                problems: check.problems,
            }));
        }
        let text = if diff == "-" {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| board_err(Code::Invalid, format!("cannot read stdin: {e}")))?;
            s
        } else {
            std::fs::read_to_string(resolve(&self.cwd, diff)).map_err(|err| {
                board_err(
                    Code::Invalid,
                    format!("Cannot read {diff}: {}", io_text(&err)),
                )
            })?
        };
        let changed = parse_diff_files(&text);

        let facts = match self.repo()?.cloned() {
            Some(repo) => {
                let map = self.svc()?.arch_map(&repo.toplevel, false)?;
                RepoFacts::from_map(Some(&map))
            }
            None => RepoFacts::default(),
        };
        let score = planscore::score(
            &plan,
            &changed,
            &ReplayFacts {
                contracts: &facts.contract_files,
                hot_files: &facts.hot_files,
                files: facts.map.then_some(&facts.files[..]),
            },
        );
        let out = ScoreOut {
            arch_map: facts.map,
            score,
        };
        e.ok(&out, || score_text(&out))
    }
}

/// Paths from `git diff --name-only` (newline) or `-z` (NUL) output, blank entries dropped.
pub(super) fn parse_diff_files(text: &str) -> Vec<String> {
    text.split(['\n', '\0'])
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

fn pct(p: Option<f64>) -> String {
    p.map_or("-".to_owned(), |p| format!("{:.1}%", p * 100.0))
}

fn files(n: usize) -> String {
    if n == 1 {
        "1 file".to_owned()
    } else {
        format!("{n} files")
    }
}

fn score_text(o: &ScoreOut) -> String {
    let s = &o.score;
    let ignored = if s.ignored > 0 {
        format!(", {} ignored (not repo-relative paths)", s.ignored)
    } else {
        String::new()
    };
    let mut lines = vec![
        format!(
            "plan score: {} tasks against {} changed{ignored} (architecture map: {})",
            s.tasks,
            files(s.changed),
            if o.arch_map { "yes" } else { "none" }
        ),
        format!(
            "recall {} ({} of {} covered), precision {} over {}",
            pct(s.recall),
            s.covered,
            s.changed,
            pct(s.precision),
            match s.precision_basis {
                PrecisionBasis::Files => "files",
                PrecisionBasis::Entries => "scope entries",
            }
        ),
        format!(
            "spillover {} ({}), concurrent collisions {} ({}), missing barriers {}{}",
            files(s.spillover.len()),
            pct(s.spillover_rate),
            files(s.collisions.len()),
            pct(s.collision_rate),
            s.barriers.len(),
            if s.scaffolded.is_empty() {
                String::new()
            } else {
                format!(" ({} stubbed by the scaffold)", s.scaffolded.len())
            }
        ),
    ];
    let mut items: Vec<String> = s
        .spillover
        .iter()
        .map(|p| format!("spillover {p}"))
        .collect();
    items.extend(
        s.collisions
            .iter()
            .map(|c| format!("collision {} (tasks {})", c.path, c.tasks.join(", "))),
    );
    items.extend(s.barriers.iter().map(|b| {
        let kind = match b.kind {
            BarrierKind::Contract => "contract",
            BarrierKind::Hot => "hot file",
        };
        format!("barrier {kind} {} (tasks {})", b.path, b.keys.join(", "))
    }));
    let idle: Vec<&str> = s
        .per_task
        .iter()
        .filter(|t| t.changed == 0)
        .map(|t| t.key.as_str())
        .collect();
    if !idle.is_empty() {
        items.push(format!(
            "no changed file in the scope of {}",
            idle.join(", ")
        ));
    }
    let body = untrusted(&items, output::Cap::ALL);
    if !body.is_empty() {
        lines.push(body);
    }
    lines.push(if s.clean {
        "clean".to_owned()
    } else {
        "not clean".to_owned()
    });
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_files_split_on_newlines_and_nuls() {
        assert_eq!(
            parse_diff_files("a.rs\r\nb/c.rs\n\n  \nd.rs"),
            ["a.rs", "b/c.rs", "d.rs"]
        );
        assert_eq!(parse_diff_files("a.rs\0b c.rs\0"), ["a.rs", "b c.rs"]);
        assert!(parse_diff_files("").is_empty());
    }
}
