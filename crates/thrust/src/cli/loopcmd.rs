//! `thrust loop` and `thrust study`. The loop itself is [`crate::service::looprun`]; this file
//! prints it, keeps it going, and asks the person for the grant.
//!
//! In thrust's own checkout a small supervisor starts the loop from a copy of the binary, so
//! the loop can move to a build it landed.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use thrust_core::goals::{Goal, Land};
use thrust_core::study::Study;

use crate::cli::*;
use crate::runner::{RunError, RunnerLock};
use crate::service::grant::{self, Grant};
use crate::service::loopbuild::{self, CHILD_ENV, EXIT_ADOPT, EXIT_HELD};
use crate::service::looprun::{self, Loop, Ticked};
use crate::service::{explore, integration};
use crate::service::{log as evlog, settings, studies, unblock};

const DEFAULT_MINUTES: u64 = 5;
/// What only `full` uses.
const FULL_OPTIONS: &[&str] = &[
    "tokens-per-day",
    "gpu-hours",
    "study-jobs",
    "boards-per-day",
    "max-failures",
    "verify",
    "study",
    "ssh-host",
];
/// An adopted build that fails sooner than this never worked.
const BROKEN_AFTER: Duration = Duration::from_secs(60);

impl Cx {
    pub(in crate::cli) fn loop_cmd(&self, e: &Emit) -> Out {
        match self.a.pos.get(1).map(String::as_str) {
            None => self.loop_run(e),
            Some("status") => self.loop_status(e),
            Some("stop") => {
                let repo = self.need_repo()?.key.clone();
                looprun::stop(&self.svc()?, &repo, "stopped by `thrust loop stop`")?;
                e.ok(&json!({ "stopped": true }), || {
                    "The loop starts nothing new. What runs finishes.".into()
                })
            }
            Some("resume") => {
                let repo = self.need_repo()?.key.clone();
                self.person("let the loop act again", "resume")?;
                looprun::resume(&self.svc()?, &repo)?;
                e.ok(&json!({ "stopped": false }), || {
                    "The loop may act again.".into()
                })
            }
            Some("allow") => self.loop_allow(e),
            Some("import") => {
                let Some(from) = self.a.pos.get(2) else {
                    return Err(usage("loop import needs the study's board.sqlite"));
                };
                let repo = self.need_repo()?.key.clone();
                let study = Store::open(std::path::Path::new(from), OpenMode::ReadOnly)?;
                let n = self.svc()?.import_failures(&study, &repo)?;
                e.ok(&n, || {
                    format!("{} failures, {} of them new.", n.found, n.added)
                })
            }
            Some(other) => Err(usage(format!("unknown loop command {other}"))),
        }
    }

    /// Only the person at a terminal gets past this.
    pub(in crate::cli) fn person(&self, what: &str, word: &str) -> Result<(), CliError> {
        grant::confirm_person(self.a.has("session"), what, word).map_err(usage)
    }

    /// [`Cx::person`], when the loop filed the proposal: what it may do next hangs on the verdict.
    pub(in crate::cli) fn person_for_proposal(
        &self,
        svc: &crate::service::Service<'_>,
        id: &str,
        word: &str,
    ) -> Result<(), CliError> {
        if crate::service::looprun::filed_by_loop(svc, id) {
            self.person(&format!("{word} a proposal of the loop"), word)?;
        }
        Ok(())
    }

    /// [`Cx::person`], when the loop made the task's board. A task that is not there passes: the
    /// command itself says so.
    pub(in crate::cli) fn person_for(
        &self,
        svc: &crate::service::Service<'_>,
        task: &str,
        what: &str,
        word: &str,
    ) -> Result<(), CliError> {
        match svc.get_task(task)? {
            Some(t) if looprun::is_loop_board(svc, &t.board_id) => self.person(what, word),
            _ => Ok(()),
        }
    }

    fn main_checkout(&self, repo: &str) -> Result<PathBuf, CliError> {
        unblock::main_worktree(repo).ok_or_else(|| usage("the main checkout was not found"))
    }

    fn loop_run(&self, e: &Emit) -> Out {
        let once = self.a.has("once");
        let minutes = match self.a.nonempty("interval") {
            None => DEFAULT_MINUTES,
            Some(n) => n
                .parse::<u64>()
                .ok()
                .filter(|n| (1..=1440).contains(n))
                .ok_or_else(|| usage("--interval is 1-1440 minutes"))?,
        };
        let repo = self.need_repo()?.key.clone();
        let root = self.main_checkout(&repo)?;
        let home = grant::default_dir();
        let own = evlog::is_thrust_checkout(&repo);
        let child = std::env::var_os(CHILD_ENV).is_some();
        let full = grant::load(&home, &repo)
            .map_err(usage)?
            .is_some_and(|g| g.full);
        if own && full && !once && !child {
            return supervise(&home);
        }
        let svc = self.svc()?;
        let lock = format!(
            "loop-{}",
            &thrust_core::outcome::hash_hex(repo.as_bytes())[..16]
        );
        let _lock = match RunnerLock::acquire(&db_path(), &lock) {
            Ok(l) => l,
            Err(RunError::Locked(m)) => {
                // The message ends with what the holder wrote about itself: its pid and start.
                let m = format!(
                    "another `thrust loop` already runs for this repository {}",
                    m.find('{').map_or("", |i| &m[i..])
                );
                if child {
                    eprintln!("loop: {m}");
                    std::process::exit(EXIT_HELD);
                }
                return Err(usage(m));
            }
            Err(x) => return Err(usage(x.to_string())),
        };
        let exe = std::env::current_exe().map_err(|x| usage(x.to_string()))?;
        let l = Loop::new(&svc, db_path(), &repo, root.clone(), exe, home.clone());
        l.recover()?;
        let mut said = Vec::new();
        loop {
            if child {
                l.new_build.replace(loopbuild::newer(&root, &home));
            }
            // A tick that could not read the ledgers is tried again; the next one may.
            let t = match l.tick() {
                Ok(t) => t,
                Err(x) if !once => {
                    eprintln!("loop: {}", x.message);
                    std::thread::sleep(Duration::from_secs(minutes * 60));
                    continue;
                }
                Err(x) => return Err(x.into()),
            };
            if once {
                l.wait_runner();
                return e.ok(&t, || tick_text(&t, &[]));
            }
            if !t.done.is_empty() || t.waiting != said {
                let (text, _) = e.ok(&t, || tick_text(&t, &said))?;
                println!("{}", text.trim_end());
                said.clone_from(&t.waiting);
            }
            if t.adopt.is_some() {
                std::process::exit(EXIT_ADOPT);
            }
            std::thread::sleep(Duration::from_secs(minutes * 60));
        }
    }

    fn loop_status(&self, e: &Emit) -> Out {
        let repo = self.need_repo()?.key.clone();
        let root = self.main_checkout(&repo)?;
        let home = grant::default_dir();
        let g = grant::load(&home, &repo).map_err(usage)?;
        let (mode, missing) = looprun::mode(&root, g.as_ref());
        let push_to = g.as_ref().and_then(|g| g.push.as_ref()).map(|p| p.name());
        let limits = g.map(|g| g.limits).unwrap_or_default();
        let mut out = json!({
            "mode": settings::autonomy_name(mode),
            "fullNeeds": missing,
            "limits": limits,
            "builds": loopbuild::read(&home),
            "pushTo": push_to,
        });
        if db_path().exists() {
            let svc = self.svc()?;
            out["spend"] = json!(looprun::spend(&svc, &repo)?);
            out["loop"] = looprun::last(&svc, &repo)?;
            out["push"] = integration::last(&svc, &repo)?;
            if let Some(x) = explore::open(&svc, &repo)? {
                out["exploration"] = json!(x);
                out["exploration"]["tokensLimit"] = json!(x.spec.tokens);
            }
        }
        e.ok(&out, || status_text(&out))
    }

    fn loop_allow(&self, e: &Emit) -> Out {
        let repo = self.need_repo()?.key.clone();
        let root = self.main_checkout(&repo)?;
        let home = grant::default_dir();
        let mut g = grant::load(&home, &repo)
            .map_err(usage)?
            .unwrap_or_default();
        if self.a.has("off") {
            // Taking power away needs no confirmation.
            g.full = false;
            g.push = None;
            grant::save(&home, &repo, &g).map_err(usage)?;
            return e.ok(&json!({ "full": false }), || {
                "The loop only files proposals now, and nothing is pushed.".into()
            });
        }
        let l = &mut g.limits;
        set(&mut l.tokens_per_day, self.a.nonempty("tokens-per-day"))?;
        set(&mut l.gpu_hours_per_week, self.a.nonempty("gpu-hours"))?;
        if l.gpu_hours_per_week
            .is_some_and(|h| !h.is_finite() || h < 0.0)
        {
            return Err(usage("--gpu-hours must be 0 or more"));
        }
        set(&mut l.study_jobs, self.a.nonempty("study-jobs"))?;
        set(&mut l.boards_per_day, self.a.nonempty("boards-per-day"))?;
        set(&mut l.max_failures, self.a.nonempty("max-failures"))?;
        if let Some(v) = self.a.nonempty("verify") {
            g.verify = argv(v)?;
        }
        if let Some(h) = self.a.nonempty("ssh-host") {
            if h.starts_with('-') || h.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(usage("--ssh-host is one host name"));
            }
            g.ssh_host = Some(h.to_owned());
        }
        let mut shown = Vec::new();
        for name in crate::cli::args::list(self.a.nonempty("study")) {
            let file = grant::studies(&root)
                .map_err(usage)?
                .ok_or_else(|| usage("this repository has no .thrust/studies.json"))?;
            let s = file
                .studies
                .iter()
                .find(|s| s.name == name)
                .ok_or_else(|| usage(format!("no study {name}")))?;
            g.studies
                .insert(name.clone(), grant::study_hash(&root, s).map_err(usage)?);
            // An approval says it all again, so leaving the option out takes this one back.
            let code = self.a.has("code-variants");
            if code {
                g.code_variants.insert(name);
            } else {
                g.code_variants.remove(&name);
            }
            shown.push(study_text(s, code));
        }
        if self.a.has("code-variants") && shown.is_empty() {
            return Err(usage("--code-variants goes with --study <name>"));
        }
        let mut goals = Vec::new();
        for name in crate::cli::args::list(self.a.nonempty("goal")) {
            let file = grant::goals(&root)
                .map_err(usage)?
                .ok_or_else(|| usage("this repository has no .thrust/goals.json"))?;
            let goal = file
                .goals
                .iter()
                .find(|x| x.name == name)
                .ok_or_else(|| usage(format!("no goal {name}")))?;
            g.goals
                .insert(name, grant::goal_hash(&root, goal).map_err(usage)?);
            goals.push(goal_text(goal));
        }
        if let Some(title) = self.a.nonempty("todo") {
            let items = grant::todos(&root).map_err(usage)?;
            let item = items
                .iter()
                .find(|i| i.title == title.trim())
                .ok_or_else(|| usage(format!("the TODO file has no item \"{title}\"")))?;
            g.todos.insert(item.title.clone(), item.hash());
            goals.push(format!("TODO item: {}\n{}", item.title, item.body));
        }
        if let Some(t) = self.a.nonempty("push") {
            g.push = Some(integration::target(&root, t).map_err(usage)?);
        }
        // A permission of its own leaves the loop's mode as it is.
        let own = ["push", "goal", "todo"]
            .iter()
            .any(|o| self.a.nonempty(o).is_some());
        let full = !own || FULL_OPTIONS.iter().any(|o| self.a.nonempty(o).is_some());
        g.full |= full;
        g.at = crate::clock::iso(crate::clock::Clock::now());
        if full && g.verify.is_empty() {
            return Err(usage(
                "name the verify command of the loop's boards with --verify \"<command>\"",
            ));
        }
        let missing = g.missing();
        if full && !missing.is_empty() {
            return Err(usage(format!("still to set: {}", missing.join(", "))));
        }
        if std::io::stdout().is_terminal() {
            println!("{}", allow_text(&g, &shown, &goals));
        }
        let what = if full {
            "let the loop plan, run and land work here"
        } else {
            "give this permission"
        };
        self.person(what, "allow")?;
        grant::save(&home, &repo, &g).map_err(usage)?;
        e.ok(&json!({ "full": g.full, "grant": g }), || {
            if !full {
                return "Allowed.".into();
            }
            "Allowed. `thrust loop` starts it, `thrust loop stop` ends it.".into()
        })
    }

    /// `study ls|show <name>`: what `.thrust/studies.json` plans and what ran.
    pub(in crate::cli) fn study(&self, e: &Emit) -> Out {
        let repo = self.need_repo()?.key.clone();
        let root = self.main_checkout(&repo)?;
        let file = grant::studies(&root).map_err(usage)?;
        let all = file.map(|f| f.studies).unwrap_or_default();
        let runs = if db_path().exists() {
            studies::runs(&self.svc()?, &repo)?
        } else {
            Vec::new()
        };
        let g = grant::load(&grant::default_dir(), &repo)
            .map_err(usage)?
            .unwrap_or_default();
        if self.a.pos.get(1).is_some_and(|v| v == "close") {
            let key = self.a.need(2, "run key")?;
            self.person("end a study run without its result", "close")?;
            studies::close(&self.svc()?, &repo, key)?;
            return e.ok(&json!({"key": key, "state": "failed"}), || {
                format!("run {key} is closed; a job it still has is yours to cancel")
            });
        }
        let one = match self.a.pos.get(1).map_or("ls", String::as_str) {
            "ls" => None,
            "show" => Some(self.a.need(2, "study name")?.to_owned()),
            other => return Err(usage(format!("unknown study command {other}"))),
        };
        if let Some(name) = &one
            && !all.iter().any(|s| s.name == *name)
        {
            return Err(usage(format!("no study {name}")));
        }
        let picked: Vec<(&Study, Vec<_>)> = all
            .iter()
            .filter(|s| one.as_ref().is_none_or(|n| s.name == *n))
            .map(|s| (s, runs.iter().filter(|r| r.study == s.name).collect()))
            .collect();
        let rows: Vec<Value> = picked
            .iter()
            .map(|(s, runs)| {
                let runs: Vec<Value> = runs
                    .iter()
                    .map(|r| {
                        json!({
                            "key": r.key, "hypothesis": r.hypothesis, "state": r.state.as_str(),
                            "attempt": r.attempt, "series": r.series, "value": r.value,
                            "verdict": r.verdict.map(|v| v.as_str()), "blockedBy": r.blocked_by,
                            "commit": r.commit,
                        })
                    })
                    .collect();
                json!({"name": s.name, "metric": s.metric, "approved": g.approves(&root, s),
                       "runs": runs})
            })
            .collect();
        e.ok(&json!({ "studies": rows }), || {
            if picked.is_empty() {
                return "no studies; see `thrust help loop`".into();
            }
            let items: Vec<String> = picked
                .iter()
                .map(|(s, runs)| {
                    let mut t = match one {
                        Some(_) => study_text(s, false),
                        None => s.name.clone(),
                    };
                    if !g.approves(&root, s) {
                        t.push_str(" (not approved)");
                    }
                    for r in runs {
                        t.push_str(&format!(
                            "\n  {} {}{} {}{}{}",
                            r.key,
                            r.hypothesis,
                            r.commit
                                .get(..12)
                                .map_or(String::new(), |c| format!(" at {c}")),
                            r.state.as_str(),
                            r.verdict
                                .map_or(String::new(), |v| format!(" {}", v.as_str())),
                            r.value.map_or(String::new(), |v| format!(" {v}")),
                        ));
                    }
                    t
                })
                .collect();
            untrusted(
                &items,
                Cap {
                    max_items: 50,
                    item: 4_000,
                },
            )
        })
    }
}

/// Starts the loop from the adopted build and starts it again when it adopts another. A build
/// that dies at once is dropped for the one before it.
fn supervise(home: &std::path::Path) -> Out {
    let own = std::env::current_exe().map_err(|x| usage(x.to_string()))?;
    loop {
        let adopted = loopbuild::read(home)
            .current
            .map(|b| loopbuild::binary(home, &b))
            .filter(|p| p.exists());
        let began = Instant::now();
        let status = Command::new(adopted.as_ref().unwrap_or(&own))
            .args(std::env::args_os().skip(1))
            .env(CHILD_ENV, "1")
            .status()
            .map_err(|x| usage(x.to_string()))?;
        match status.code() {
            Some(EXIT_ADOPT) => {}
            Some(0) => return Ok((String::new(), 0)),
            Some(EXIT_HELD) => return Err(usage("the loop did not start")),
            _ if adopted.is_some() && began.elapsed() < BROKEN_AFTER => {
                eprintln!("loop: the adopted build failed at once; going back");
                loopbuild::roll_back(home).map_err(usage)?;
            }
            code => return Err(usage(format!("the loop ended with {code:?}"))),
        }
    }
}

fn set<T: std::str::FromStr>(to: &mut Option<T>, text: Option<&str>) -> Result<(), CliError> {
    if let Some(t) = text {
        *to = Some(
            t.parse()
                .map_err(|_| usage(format!("{t} is not a number the limits take")))?,
        );
    }
    Ok(())
}

/// A JSON array of words, or words split at spaces. No shell ever reads it.
fn argv(text: &str) -> Result<Vec<String>, CliError> {
    let words = if text.trim_start().starts_with('[') {
        serde_json::from_str(text).map_err(|x| usage(format!("--verify: {x}")))?
    } else {
        text.split_whitespace().map(str::to_owned).collect()
    };
    Ok(words)
}

/// What an approved goal lets run and change.
fn goal_text(g: &Goal) -> String {
    let mut t = format!(
        "goal {}: {}\n  may edit: {}\n  check: {}",
        g.name,
        g.want,
        g.paths.join(", "),
        g.verify.join(" ")
    );
    match &g.score {
        Some(s) => t.push_str(&format!(
            "\n  score: {} ({} is better, up to {} minutes)\n  it reads: {}\n  \
             one exploration: {} variants of up to {} steps, {} tokens",
            s.command.join(" "),
            s.better.as_str(),
            s.timeout_minutes,
            g.files.join(", "),
            g.variants,
            g.steps,
            g.tokens.unwrap_or(0),
        )),
        None => t.push_str("\n  no score: it is not explored, only worked on when you ask"),
    }
    if let Some(c) = &g.confirm {
        t.push_str(&format!(
            "\n  confirm: {}\n  a worker can read whatever this uses, unless it lives outside the repository",
            c.join(" ")
        ));
    }
    t.push_str(match g.land {
        Land::Auto => "\n  a confirmed winner lands without asking you",
        Land::Hold => "\n  a winner waits for your approval",
    });
    t
}

fn study_text(s: &Study, code: bool) -> String {
    let c = &s.commands;
    let mut t = format!(
        "{}: {} GPUs for {} h per job\n  scripts: {}",
        s.name,
        s.budget.gpus,
        s.budget.hours,
        s.scripts.join(", ")
    );
    for (name, argv) in [
        ("facts", &c.facts),
        ("launch", &c.launch),
        ("status", &c.status),
        ("collect", &c.collect),
    ] {
        t.push_str(&format!("\n  {name}: {}", argv.join(" ")));
    }
    for h in s.hypotheses.iter().filter(|h| !h.variants.is_empty()) {
        t.push_str(&format!(
            "\n  code variants of {}: {}",
            h.id,
            h.variants.join(", ")
        ));
    }
    if code {
        t.push_str("\n  each code variant's job runs that variant's commit");
    }
    t
}

fn allow_text(g: &Grant, shown: &[String], goals: &[String]) -> String {
    let mut t = mode_text(g, shown);
    if !goals.is_empty() {
        t.push_str("\nApproved until its text or a file it names changes:\n");
        t.push_str(&untrusted(
            goals,
            Cap {
                max_items: 20,
                item: 4_000,
            },
        ));
    }
    t
}

fn mode_text(g: &Grant, shown: &[String]) -> String {
    let l = &g.limits;
    let pushes = match &g.push {
        Some(p) => format!(
            "After every merge queue landing, the local main branch, your own commits included, is\n\
             published to {}. It is never forced.",
            p.name()
        ),
        None => "Nothing is pushed.".to_owned(),
    };
    if !g.full {
        return pushes;
    }
    let mut t = format!(
        "The loop may plan its own boards, run them and land them on the local main branch.\n\
         {pushes}\nWithin any 24 hours: {} tokens (cache reads at a tenth), {} boards.\n\
         Within any 7 days: {} GPU-hours, {} study jobs at once. It stops after {} failures.\n\
         Verify command: {}",
        l.tokens_per_day.unwrap_or(0),
        l.boards_per_day.unwrap_or(0),
        l.gpu_hours_per_week.unwrap_or(0.0),
        l.study_jobs.unwrap_or(0),
        l.max_failures.unwrap_or(0),
        g.verify.join(" "),
    );
    if let Some(h) = &g.ssh_host {
        t.push_str(&format!("\nStudies connect to: {h}"));
    }
    if !shown.is_empty() {
        t.push_str("\nThese study commands run without asking again until a file changes:\n");
        t.push_str(&untrusted(
            shown,
            Cap {
                max_items: 20,
                item: 4_000,
            },
        ));
    }
    t
}

fn data(items: &[String]) -> String {
    untrusted(
        items,
        Cap {
            max_items: 30,
            item: 600,
        },
    )
}

fn tick_text(t: &Ticked, said: &[String]) -> String {
    let mut lines: Vec<String> = t
        .done
        .iter()
        .filter(|d| d.ok)
        .map(|d| d.result.clone())
        .collect();
    if t.waiting != said {
        lines.extend(t.waiting.iter().map(|w| format!("waiting: {w}")));
    }
    if lines.is_empty() {
        return format!("loop ({}): nothing to do", t.mode);
    }
    format!("loop ({}):\n{}", t.mode, data(&lines))
}

fn status_text(v: &Value) -> String {
    let words = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|w| w.as_str().map(str::to_owned))
            .collect()
    };
    let mut t = format!("mode: {}", v["mode"].as_str().unwrap_or("manual"));
    let needs = words(&v["fullNeeds"]);
    if !needs.is_empty() {
        t.push_str(&format!("\nfull still needs: {}", needs.join(", ")));
    }
    let (s, l) = (&v["spend"], &v["limits"]);
    for (name, used, reserved, limit) in [
        (
            "tokens (24 h)",
            &s["tokens"],
            &s["tokens_reserved"],
            &l["tokens_per_day"],
        ),
        (
            "GPU-hours (7 days)",
            &s["gpu_hours"],
            &s["gpu_hours_reserved"],
            &l["gpu_hours_per_week"],
        ),
        (
            "boards (24 h)",
            &s["boards"],
            &Value::Null,
            &l["boards_per_day"],
        ),
        (
            "study jobs open",
            &s["jobs"],
            &Value::Null,
            &l["study_jobs"],
        ),
        (
            "failures in a row",
            &s["failures"],
            &Value::Null,
            &l["max_failures"],
        ),
    ] {
        let n = |v: &Value| {
            if v.is_null() {
                "0".into()
            } else {
                v.to_string()
            }
        };
        let of = if limit.is_null() {
            "no limit set".to_owned()
        } else {
            format!("of {limit}")
        };
        let held = match reserved.as_f64() {
            Some(r) if r > 0.0 => format!(" + {reserved} reserved"),
            _ => String::new(),
        };
        t.push_str(&format!("\n{name}: {}{held} {of}", n(used)));
    }
    if let Some(to) = v["pushTo"].as_str() {
        t.push_str(&format!("\nlandings are pushed to {to}"));
    }
    let last = &v["loop"];
    if let Some(why) = last["stopped"].as_str() {
        t.push_str(&format!(
            "\nstopped: {why}; `thrust loop resume` lets it act again"
        ));
    }
    if let Some(at) = last["lastTickAt"].as_str() {
        t.push_str(&format!("\nlast look: {at}"));
    }
    let mut lines: Vec<String> = words(&last["waiting"])
        .into_iter()
        .map(|w| format!("waiting: {w}"))
        .collect();
    if let Some(why) = v["push"]["error"].as_str() {
        lines.push(format!(
            "not pushed to {}: {why}; the next landing tries again",
            v["push"]["target"].as_str().unwrap_or("")
        ));
    }
    let x = &v["exploration"];
    if let Some(id) = x["id"].as_str() {
        let limit = match x["tokensLimit"].as_u64() {
            Some(n) => format!(" of {n}"),
            None => String::new(),
        };
        lines.push(format!(
            "exploration {id} of goal {}: {}{limit} tokens; `thrust explore show {id}`",
            x["goal"].as_str().unwrap_or(""),
            x["tokens"],
        ));
    }
    for a in last["actions"].as_array().into_iter().flatten() {
        lines.push(format!(
            "{} {}: {}",
            a["at"].as_str().unwrap_or(""),
            a["action"].as_str().unwrap_or(""),
            a["result"].as_str().unwrap_or("not finished"),
        ));
    }
    if !lines.is_empty() {
        t.push('\n');
        t.push_str(&data(&lines));
    }
    t
}
