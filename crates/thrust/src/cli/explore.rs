//! `thrust explore`: explorations of an approved goal, started, listed and stopped by hand. The
//! exploration itself is [`crate::service::explore`].

use crate::cli::output::{Cap, untrusted};
use crate::cli::*;
use crate::service::explore::drive::Driver;
use crate::service::explore::{self, Exploration, Filed, StepRow, Variant};
use crate::service::{Service, grant, unblock};

/// How many `explore ls` shows.
const LISTED: u32 = 20;

impl Cx {
    pub(in crate::cli) fn explore(&self, e: &Emit) -> Out {
        let repo = self.need_repo()?.key.clone();
        let name = self.a.pos.get(2).map(String::as_str);
        match self.a.pos.get(1).map(String::as_str) {
            Some("start") => self.explore_start(e, &repo, name),
            Some(what @ ("ls" | "show" | "stop")) => {
                if !db_path().exists() {
                    return e.ok(&json!({ "explorations": [] }), || NONE.into());
                }
                let svc = self.svc()?;
                if what == "ls" {
                    let all = explore::list(&svc, &repo, LISTED)?;
                    return e.ok(&json!({ "explorations": all }), || list_text(&all));
                }
                let found = match name {
                    Some(id) => explore::get(&svc, &repo, id)?,
                    None => match explore::list(&svc, &repo, 1)?.pop() {
                        Some(x) => x,
                        None => return Err(usage(NONE)),
                    },
                };
                if what == "show" {
                    let vs = explore::variants(&svc, &found.id)?;
                    let steps = explore::steps(&svc, &found.id)?;
                    return e.ok(
                        &json!({ "exploration": found, "variants": vs, "steps": steps }),
                        || show_text(&found, &vs, &steps),
                    );
                }
                let root = self.explore_root(&repo)?;
                let ended = explore::stop(&svc, &db_path(), &root, &found)?;
                e.ok(&json!({ "id": found.id, "ended": ended }), || {
                    if ended {
                        format!("Exploration {} is stopped.", found.id)
                    } else {
                        format!("Exploration {} is stopping; its workers end now.", found.id)
                    }
                })
            }
            _ => Err(usage(
                "explore start <goal> | ls | show [<id>] | stop [<id>]",
            )),
        }
    }

    fn explore_root(&self, repo: &str) -> Result<std::path::PathBuf, CliError> {
        unblock::main_worktree(repo).ok_or_else(|| usage("the main checkout was not found"))
    }

    /// Runs in the foreground until the exploration ends. An open one of the same goal goes on
    /// from its recorded steps.
    fn explore_start(&self, e: &Emit, repo: &str, goal: Option<&str>) -> Out {
        let goal = goal.ok_or_else(|| usage("explore start <goal>"))?;
        if std::env::var_os("THRUST_HEADLESS").is_some() {
            return Err(usage("a headless worker cannot start an exploration"));
        }
        let root = self.explore_root(repo)?;
        let home = grant::default_dir();
        let approved = explore::approved_goal(&home, repo, &root, goal)?;
        let svc = self.svc()?;
        let id = match explore::open(&svc, repo)? {
            Some(open) if open.goal == goal => {
                if explore::driven(&db_path(), &open.id)? {
                    return Err(usage(format!("exploration {} already runs", open.id)));
                }
                eprintln!("explore: going on with {}", open.id);
                open.id
            }
            Some(open) => {
                return Err(usage(format!(
                    "exploration {} of goal {} is still open: `thrust explore stop {}` ends it",
                    open.id, open.goal, open.id
                )));
            }
            None => {
                // A winner that waited for another board is filed before the goal is tried again.
                let waiting = explore::unfiled(&svc, repo)?;
                if let Some(won) = waiting.into_iter().find(|x| x.goal == goal) {
                    return self.explore_end(e, &svc, &root, won);
                }
                explore::begin(&svc, repo, &root, (&approved.0, &approved.1), "user", "")?
            }
        };
        let say = |m: &str| eprintln!("explore: {m}");
        let ended = Driver::new(&svc, db_path(), root.clone(), home, &say).run(repo, &id)?;
        self.explore_end(e, &svc, &root, ended)
    }

    fn explore_end(
        &self,
        e: &Emit,
        svc: &Service<'_>,
        root: &std::path::Path,
        x: Exploration,
    ) -> Out {
        let mut said = String::new();
        if x.state == "won" {
            said = match explore::file(svc, &grant::default_dir(), root, &x)? {
                Filed::Waits(board) => format!(
                    "The winner waits: board {board} is open. `thrust explore start {}` files it \
                     afterwards.",
                    x.goal
                ),
                Filed::Board { id, held: true } => {
                    format!("The winner is on board {id} and waits for your approval to land.")
                }
                Filed::Board { id, held: false } => {
                    format!("The winner is on board {id} and lands through the merge queue.")
                }
                Filed::Conflict => "The winner conflicts with main, so it was not filed.".into(),
            };
        }
        let x = explore::get(svc, &x.repo_root, &x.id)?;
        let vs = explore::variants(svc, &x.id)?;
        let steps = explore::steps(svc, &x.id)?;
        e.ok(
            &json!({ "exploration": x, "variants": vs, "steps": steps, "landing": said }),
            || {
                format!("{}\n{said}", show_text(&x, &vs, &steps))
                    .trim_end()
                    .to_owned()
            },
        )
    }
}

const NONE: &str = "No explorations here.";

fn number(v: Option<f64>) -> String {
    v.map_or_else(|| "-".into(), |v| v.to_string())
}

fn line(x: &Exploration) -> String {
    let base = (!x.base.is_empty()).then(|| x.base.iter().sum::<f64>() / x.base.len() as f64);
    let mut l = format!(
        "{}  {}  {}  score {} -> {}  {} tokens",
        x.id,
        x.goal,
        x.state,
        number(base),
        number(x.best_score),
        x.tokens
    );
    if let Some(b) = &x.board_id {
        l += &format!("  board {b}");
    }
    l
}

pub(in crate::cli) fn list_text(all: &[Exploration]) -> String {
    if all.is_empty() {
        return NONE.into();
    }
    all.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn show_text(x: &Exploration, vs: &[Variant], steps: &[StepRow]) -> String {
    let mut out = vec![line(x)];
    let mut said = Vec::new();
    if let Some(r) = &x.result {
        said.push(format!("result: {r}"));
    }
    for v in vs {
        let why = v
            .why
            .as_ref()
            .map(|w| format!(" ({w})"))
            .unwrap_or_default();
        said.push(format!(
            "variant {} {}{why}: {}",
            v.variant, v.state, v.route
        ));
        for s in steps.iter().filter(|s| s.variant == v.variant) {
            out.push(format!(
                "  v{} step {}: {}, score {}, {} tokens, {:.0} min",
                s.variant,
                s.step,
                s.state,
                number(s.score),
                s.tokens,
                s.minutes
            ));
            for (what, text) in [
                ("plan", Some(&s.plan)),
                ("note", Some(&s.note)),
                ("why", s.why.as_ref()),
            ] {
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    said.push(format!("v{} step {} {what}: {t}", s.variant, s.step));
                }
            }
        }
    }
    if !said.is_empty() {
        out.push(untrusted(&said, Cap::ALL));
    }
    out.join("\n")
}
