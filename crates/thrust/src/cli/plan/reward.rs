use std::io::{BufRead, BufReader, Read};

use serde::Deserialize;
use thrust_core::execmode::ExecMode;
use thrust_core::planreward::{self, Facts, Reward};

use crate::cli::*;
use crate::service::calibrate::RepoFacts;

use super::score::parse_diff_files;

#[derive(Deserialize)]
struct Row {
    completion: serde_json::Value,
    #[serde(default)]
    changed: Vec<String>,
    mode: Option<ExecMode>,
    facts: Option<Facts>,
}

impl Cx {
    fn reward_facts(&self) -> Result<Facts, CliError> {
        let Some(repo) = self.repo()?.cloned() else {
            return Ok(Facts::default());
        };
        let map = self.svc()?.arch_map(&repo.toplevel, false)?;
        let repo = RepoFacts::from_map(Some(&map));
        Ok(Facts {
            contracts: repo.contracts,
            contract_files: repo.contract_files,
            hot_files: repo.hot_files,
            files: Some(repo.files),
            churn: repo.churn,
            tests_for: repo.tests_for,
        })
    }

    pub(in crate::cli) fn plan_reward(&self, e: &Emit) -> Out {
        if self.a.has("export-facts") {
            if !e.json
                || self.a.has("reward")
                || self.a.pos.len() != 2
                || ["facts", "mode", "batch", "plan", "diff-files"]
                    .iter()
                    .any(|flag| self.a.nonempty(flag).is_some())
            {
                return Err(usage("use plan score --export-facts --json"));
            }
            return e.ok(&self.reward_facts()?, String::new);
        }
        let mode = self
            .a
            .nonempty("mode")
            .map(ExecMode::parse)
            .transpose()
            .map_err(usage)?
            .unwrap_or(ExecMode::Default);
        let facts = if let Some(path) = self.a.nonempty("facts") {
            serde_json::from_str(&self.reward_input(path)?)
                .map_err(|err| usage(format!("invalid facts {path}: {err}")))?
        } else if self.a.nonempty("batch").is_some() {
            Facts::default()
        } else {
            self.reward_facts()?
        };
        if let Some(path) = self.a.nonempty("batch") {
            if !e.json
                || self.a.nonempty("plan").is_some()
                || self.a.pos.len() != 2
                || self.a.nonempty("diff-files").is_some()
                || (path == "-" && self.a.nonempty("facts") == Some("-"))
            {
                return Err(usage(
                    "--batch needs --json and accepts plan and changed files in each row",
                ));
            }
            let reader: Box<dyn BufRead> = if path == "-" {
                Box::new(std::io::stdin().lock())
            } else {
                Box::new(BufReader::new(
                    std::fs::File::open(resolve(&self.cwd, path))
                        .map_err(|err| usage(format!("cannot open {path}: {err}")))?,
                ))
            };
            return batch(reader, &facts, mode);
        }
        let path = self
            .a
            .nonempty("plan")
            .or_else(|| self.a.pos.get(2).map(String::as_str))
            .ok_or_else(|| usage("missing plan file: --plan <plan.json>"))?;
        if [
            Some(path),
            self.a.nonempty("diff-files"),
            self.a.nonempty("facts"),
        ]
        .into_iter()
        .filter(|p| *p == Some("-"))
        .count()
            > 1
        {
            return Err(usage("only one reward input can use stdin"));
        }
        let changed = self
            .a
            .nonempty("diff-files")
            .map(|p| self.reward_input(p).map(|s| parse_diff_files(&s)))
            .transpose()?
            .unwrap_or_default();
        let reward = planreward::score(&self.reward_input(path)?, &changed, &facts, mode);
        e.ok(&reward, || {
            let details = untrusted(&reward.diagnostics, output::Cap::ALL);
            format!(
                "plan reward {:.3} ({})\n{details}",
                reward.scalar,
                mode.as_str()
            )
        })
    }

    fn reward_input(&self, path: &str) -> Result<String, CliError> {
        let read = if path == "-" {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input).map(|_| input)
        } else {
            std::fs::read_to_string(resolve(&self.cwd, path))
        };
        read.map_err(|err| usage(format!("cannot read {path}: {err}")))
    }
}

fn batch(reader: impl BufRead, facts: &Facts, mode: ExecMode) -> Out {
    let mut output = String::new();
    for line in reader.lines() {
        let line = line.map_err(|err| usage(format!("cannot read batch: {err}")))?;
        if line.trim().is_empty() {
            continue;
        }
        let reward = match serde_json::from_str::<Row>(&line) {
            Ok(row) => {
                let text = match row.completion {
                    serde_json::Value::String(text) => text,
                    value => value.to_string(),
                };
                planreward::score(
                    &text,
                    &row.changed,
                    row.facts.as_ref().unwrap_or(facts),
                    row.mode.unwrap_or(mode),
                )
            }
            Err(err) => Reward::invalid(mode, vec![format!("invalid batch row: {err}")]),
        };
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&json_line(&reward));
    }
    Ok((output, 0))
}
