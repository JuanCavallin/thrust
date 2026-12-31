//! The `thrust run` command line.

use super::*;

/// The `thrust run` flags that beat a value in `.thrust/settings.json`; `None` was not given.
pub(super) struct RunFlags {
    mode: Option<ExecMode>,
    workers: Option<Workers>,
    turn_cap: Option<u32>,
    timeout: Option<Duration>,
    adaptive_route: Option<adaptive::Mode>,
}

/// Fills `opts` from the flags, else the main worktree's `.thrust/settings.json`, else the
/// execution mode's preset ([`ExecMode::Default`] when none is named) and the built-in values.
/// Returns the log line naming what the mode decided. A setting the run would use but cannot
/// read refuses it; one a flag replaces is not looked at.
pub(super) fn apply_settings(opts: &mut RunOptions, flags: &RunFlags) -> Result<String, String> {
    use crate::service::settings::{ADAPTIVE_ROUTE, RepoSettings};
    let s = RepoSettings::of_repo(&opts.cwd)?;
    let mode = match flags.mode {
        Some(m) => m,
        None => s.run_mode()?.unwrap_or(ExecMode::Default),
    };
    let workers = match flags.workers {
        Some(w) => Some((w, mode::Source::Flag)),
        None => s.workers()?.map(|w| (w, mode::Source::Settings)),
    };
    opts.session.turn_cap = match flags.turn_cap {
        Some(n) => Some(n),
        None => s.turn_cap()?,
    };
    opts.session.timeout = match flags.timeout {
        Some(d) => d,
        None => s.timeout()?.unwrap_or(DEFAULT_TIMEOUT),
    };
    opts.adaptive_route = match flags.adaptive_route {
        Some(m) => m,
        None => s.experiment(ADAPTIVE_ROUTE)?.unwrap_or(adaptive::Mode::Off),
    };
    s.check_other_experiments(|k| std::env::var(k).ok())?;
    let r = mode::resolve(
        mode,
        &mode::Explicit {
            workers,
            continuation: recover::continuation_env(),
        },
    );
    opts.workers = r.workers;
    opts.continuation = r.continuation;
    Ok(r.to_string())
}

/// `usage.onLimit` in the repo's `.thrust/settings.json`; `ask` when the file, the key or valid
/// JSON is missing.
pub fn standing_policy(root: &Path) -> OnLimit {
    crate::service::settings::read_text(root)
        .and_then(|t| serde_json::from_str::<thrust_core::setup::Settings>(&t).ok())
        .map_or(OnLimit::Ask, |s| s.usage.on_limit)
}

/// A positive whole number of minutes.
pub(super) fn parse_minutes(v: &str) -> Option<Duration> {
    let n = v.parse::<u32>().ok().filter(|&n| n > 0)?;
    Some(Duration::from_secs(u64::from(n) * 60))
}

/// `thrust run ...`: exit 0 when the run ends, 1 when it is refused or aborted, 2 on usage.
pub fn cli(argv: &[String]) -> i32 {
    let mut board = None;
    let mut workers = None;
    let mut mode = None;
    let mut reserve = None;
    let mut session_mem = None;
    let mut turn_cap = None;
    let mut timeout = None;
    let mut json = false;
    let mut on_limit = None;
    let mut adaptive_route = None;
    let mut route_token_budget = None;
    let mut unattended = false;
    let mut request: Option<PathBuf> = None;
    let mut minutes = None;
    let mut at_least = None;
    let usage = |m: &str| {
        say_err!("thrust run: {m}\n{USAGE}");
        2
    };
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--board" => board = it.next().cloned(),
            "--workers" => match Workers::parse(it.next().map_or("", String::as_str)) {
                Ok(w) => workers = Some(w),
                Err(e) => return usage(&e),
            },
            "--mode" => match ExecMode::parse(it.next().map_or("", String::as_str)) {
                Ok(m) => mode = Some(m),
                Err(e) => return usage(&format!("--mode: {e}")),
            },
            "--reserve" => match admit::parse_size(it.next().map_or("", String::as_str)) {
                Ok(n) => reserve = Some(n),
                Err(e) => return usage(&e),
            },
            "--session-mem" => match admit::parse_size(it.next().map_or("", String::as_str)) {
                Ok(n) => session_mem = Some(n),
                Err(e) => return usage(&e),
            },
            "--turn-cap" => match it.next().and_then(|v| v.parse::<u32>().ok()) {
                Some(n) if n > 0 => turn_cap = Some(n),
                _ => return usage("--turn-cap needs a positive number"),
            },
            "--timeout" => match it.next().and_then(|v| parse_timeout(v)) {
                Some(d) => timeout = Some(d),
                None => return usage("--timeout needs a duration like 30m"),
            },
            "--on-usage-limit" => match it.next().and_then(|v| OnLimit::parse(v)) {
                Some(p) => on_limit = Some(p),
                None => return usage("--on-usage-limit must be ask, switch or wait"),
            },
            "--adaptive-route" => match it.next().and_then(|v| adaptive::Mode::parse(v)) {
                Some(mode) => adaptive_route = Some(mode),
                None => return usage("--adaptive-route needs off, shadow or on"),
            },
            "--route-token-budget" => match it.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(n) if n > 0 => route_token_budget = Some(n),
                _ => return usage("--route-token-budget needs a positive integer"),
            },
            "--json" => json = true,
            "--unattended" => unattended = true,
            "--request" => match it.next().filter(|v| !v.is_empty()) {
                Some(f) => request = Some(f.into()),
                None => return usage("--request needs a file"),
            },
            "--minutes" => match it.next().and_then(|v| parse_minutes(v)) {
                Some(d) => minutes = Some(d),
                None => return usage("--minutes needs a positive number"),
            },
            "--at-least" => match it.next().and_then(|v| parse_minutes(v)) {
                Some(d) => at_least = Some(d),
                None => return usage("--at-least needs a positive number of minutes"),
            },
            other => return usage(&format!("unknown argument {other}")),
        }
    }
    // A standing answer and an unattended run are the person's: a worker session may neither
    // give nor inherit one.
    let worker = ["THRUST_HEADLESS", "THRUST_SESSION"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    if !unattended && (request.is_some() || minutes.is_some() || at_least.is_some()) {
        return usage("--request, --minutes and --at-least need --unattended");
    }
    let unattended = match (unattended, request) {
        (false, _) => None,
        (true, _) if worker => return usage("only a user can set --unattended"),
        (true, None) => return usage("--unattended needs --request <file>"),
        (true, Some(_)) if on_limit == Some(OnLimit::Ask) => {
            return usage("--unattended has nobody to ask: use --on-usage-limit wait or switch");
        }
        (true, Some(_)) if minutes.zip(at_least).is_some_and(|(m, l)| l > m) => {
            return usage("--at-least cannot be over --minutes");
        }
        (true, Some(file)) => match std::fs::read_to_string(&file) {
            Ok(request) => Some(UnattendedOptions {
                request,
                limit: minutes,
                at_least,
                pace: controller::Pace::default(),
            }),
            Err(e) => {
                say_err!("thrust run: {}: {e}", file.display());
                return 1;
            }
        },
    };
    let reserve = match reserve {
        Some(n) => n,
        None => match std::env::var(RESERVE_ENV) {
            Ok(v) if !v.trim().is_empty() => match admit::parse_size(&v) {
                Ok(n) => n,
                Err(e) => return usage(&format!("{RESERVE_ENV}: {e}")),
            },
            _ => admit::DEFAULT_RESERVE,
        },
    };
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            say_err!("thrust run: {e}");
            return 1;
        }
    };
    let db = crate::cli::db_path();
    // Only an unattended run can make its own board.
    if !db.exists() && unattended.is_none() {
        say_err!("thrust run: no board database at {}", db.display());
        return 1;
    }
    let mut store = match Store::open(&db, OpenMode::ReadWrite) {
        Ok(s) => s,
        Err(e) => {
            say_err!("thrust run: {e}");
            return 1;
        }
    };
    clock::install(&mut store);
    let repo = thrust_git::repo_key(&cwd).ok().flatten();
    let fold_case = repo
        .as_ref()
        .map_or(cfg!(any(windows, target_os = "macos")), |r| r.fold_case);
    let board = match board {
        Some(b) => b,
        None => {
            let Some(r) = &repo else {
                return usage("--board is required outside a repository");
            };
            let svc = Service::new(&store, fold_case);
            let found = match &unattended {
                Some(u) => svc.unattended_board(r, &cwd, &u.request),
                None => svc.resolve_board(&r.key, None),
            };
            match found {
                Ok(b) => b.id,
                Err(e) => {
                    say_err!("thrust run: {e}");
                    return 1;
                }
            }
        }
    };
    let claude: OsString = std::env::var_os("THRUST_CLAUDE_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "claude".into());
    let thrust = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("thrust"));
    let mut opts = RunOptions::new(
        board,
        SessionConfig {
            claude,
            thrust,
            db,
            turn_cap: None,
            timeout: DEFAULT_TIMEOUT,
            env: Vec::new(),
        },
        cwd,
    );
    opts.reserve = reserve;
    opts.session_mem = session_mem;
    opts.route_token_budget = route_token_budget;
    let flags = RunFlags {
        mode,
        workers,
        turn_cap,
        timeout,
        adaptive_route,
    };
    match apply_settings(&mut opts, &flags) {
        Ok(line) => say_err!("thrust run: {line}"),
        Err(e) => {
            say_err!("thrust run: {e}");
            return 1;
        }
    }
    if route_token_budget.is_some() && opts.adaptive_route == adaptive::Mode::Off {
        return usage("--route-token-budget requires --adaptive-route shadow or on");
    }
    opts.on_limit = match on_limit {
        Some(_) if worker => {
            return usage("only a user can set --on-usage-limit");
        }
        Some(p) => p,
        None if worker => OnLimit::Ask,
        None => repo
            .as_ref()
            .map_or(OnLimit::Ask, |r| standing_policy(&r.toplevel)),
    };
    if unattended.is_some() && opts.on_limit == OnLimit::Ask {
        opts.on_limit = OnLimit::Wait;
    }
    opts.unattended = unattended;
    let mut log = |line: &str| say_err!("thrust run: {line}");
    for h in install_stop_handlers() {
        log(&format!(
            "could not install the {h} handler; that signal ends the run uncleanly"
        ));
    }
    match run(&store, fold_case, opts, &mut log) {
        Ok(rep) => {
            if json {
                say_out!("{}", serde_json::to_string(&rep).unwrap_or_default());
            } else {
                say_out!(
                    "run {}: {} session(s), {}{}{}",
                    rep.run_id,
                    rep.sessions.len(),
                    rep.workers_max.map_or_else(
                        || "unlimited workers".to_owned(),
                        |n| format!("up to {n} at once")
                    ),
                    match rep.step_downs.len() {
                        0 => String::new(),
                        n => format!(", {n} low-memory step-down(s)"),
                    },
                    rep.aborted
                        .as_deref()
                        .map(|a| format!("; aborted: {a}"))
                        .unwrap_or_default()
                );
                if !rep.goals.is_empty() {
                    let met = rep.goals.iter().filter(|g| g.status == GoalStatus::Met);
                    say_out!(
                        "{} of {} goals met, {} branch(es) not merged, {} goal check(s) replaced; \
                         see `thrust board report`",
                        met.count(),
                        rep.goals.len(),
                        rep.unmerged.len(),
                        rep.replaced_checks.len()
                    );
                }
            }
            i32::from(rep.aborted.is_some())
        }
        // Refused (another runner, a board it cannot run, the wrong repository) is 1, like an
        // abort; 2 is only for usage errors, reported above.
        Err(e) => {
            say_err!("thrust run: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rails_reach_the_session_and_flags_beat_them() {
        let dir = tempfile::tempdir().unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(ok.success());
        std::fs::create_dir_all(dir.path().join(".thrust")).unwrap();
        std::fs::write(
            dir.path().join(crate::service::setup::SETTINGS_FILE),
            r#"{"rails":{"turnCap":40,"timeout":"1h"}}"#,
        )
        .unwrap();
        let caps = |flags: RunFlags| {
            let session = SessionConfig {
                claude: "claude".into(),
                thrust: PathBuf::from("thrust"),
                db: PathBuf::from("board.sqlite"),
                turn_cap: None,
                timeout: DEFAULT_TIMEOUT,
                env: Vec::new(),
            };
            let mut opts = RunOptions::new("b".into(), session, dir.path().to_path_buf());
            apply_settings(&mut opts, &flags).unwrap();
            (opts.session.turn_cap, opts.session.timeout)
        };
        let none = || RunFlags {
            mode: None,
            workers: None,
            turn_cap: None,
            timeout: None,
            adaptive_route: None,
        };
        assert_eq!(caps(none()), (Some(40), Duration::from_secs(3600)));
        let flags = RunFlags {
            turn_cap: Some(7),
            timeout: Some(Duration::from_secs(60)),
            ..none()
        };
        assert_eq!(caps(flags), (Some(7), Duration::from_secs(60)));
    }
}
