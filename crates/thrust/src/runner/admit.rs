//! Admission policy: how many sessions may start now (runner resilience spec §2). Pure: the
//! runner supplies live [`Inputs`] and acts on the [`Decision`]. Admission is machine-wide:
//! `others` counts the open sessions of every other live run, whatever its board.
//!
//! - `floor = reserve` (default [`DEFAULT_RESERVE`]); `critical = reserve / 2`.
//! - `effective = available - warming * per_session`: sessions younger than [`WARMUP`] do not
//!   show in free memory yet. Everything but the step-down uses `effective`.
//! - Limit: `Fixed(n)` is n (per run). `Auto { max }` shares the machine-wide cap
//!   `min(max, cpus / 2)` (`min(max, 2)` with unknown memory) with the other runs: its share is
//!   `cap - others`, then `min(share, ready + active, 1 + (effective - floor) / per_session)`,
//!   at least 1 when nothing runs elsewhere. A share of 0 waits for a slot.
//! - `Unlimited` uses ready tasks and memory to size each batch.
//! - Memory gate (all policies): each more session needs `per_session` above the floor. With
//!   nothing running anywhere the first session is always allowed, so a board makes progress.
//! - `StepDown` when `available < critical` and at least two of this run's sessions run.
//!
//! After a step-down claiming waits ([`StepDownWait`]): longer each time while memory stays
//! short, so a machine that cannot hold the sessions does not start and kill them in a loop.
//!
//! What starts first ([`order_ready`]): setup tasks, then the ready task with the longest
//! remaining chain of estimated minutes, so the critical path is never left for last.

use std::fmt;
use std::time::{Duration, Instant};

use crate::proc::MemInfo;

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Memory kept free for the rest of the machine when `--reserve`/`THRUST_RUN_RESERVE` is unset.
pub const DEFAULT_RESERVE: u64 = 2 * GIB;
/// `--workers auto` without a number.
pub const DEFAULT_AUTO_MAX: usize = 4;
/// Workers allowed with unknown memory in auto mode, machine-wide.
const UNKNOWN_MEM_WORKERS: usize = 2;
/// How long a new session's memory is charged up front: until then free memory does not show
/// it yet.
pub const WARMUP: Duration = Duration::from_secs(90);

/// The step-down wait doubles at most this many times (60 s grows to 16 minutes).
const STEP_DOWN_DOUBLINGS: u32 = 4;
/// A step-down this long after the last wait ended starts over at the base wait.
pub const STEP_DOWN_CALM: Duration = Duration::from_secs(30 * 60);

/// How long claiming waits after low-memory step-downs: the base wait after the first, doubled
/// for each one that follows within [`STEP_DOWN_CALM`] of the last wait's end, up to 16 times
/// the base.
#[derive(Debug, Clone, Copy, Default)]
pub struct StepDownWait {
    streak: u32,
    until: Option<Instant>,
}

impl StepDownWait {
    /// Records a step-down at `now` and returns the wait it starts.
    pub fn record(&mut self, now: Instant, base: Duration) -> Duration {
        let calm = self
            .until
            .is_none_or(|t| now.saturating_duration_since(t) >= STEP_DOWN_CALM);
        self.streak = if calm {
            0
        } else {
            (self.streak + 1).min(STEP_DOWN_DOUBLINGS)
        };
        let wait = base.saturating_mul(1 << self.streak);
        self.until = now.checked_add(wait);
        wait
    }

    /// Whether claiming must still wait at `now`. With no session `running` it never does: the
    /// pressure this run added is gone, and one session is always allowed.
    pub fn holds(&self, now: Instant, running: usize) -> bool {
        running > 0 && self.until.is_some_and(|t| now < t)
    }
}

/// `--workers N | auto | auto:N | unlimited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workers {
    Fixed(usize),
    Auto { max: usize },
    Unlimited,
}

impl Workers {
    /// Parses a positive count, an auto policy, or unlimited.
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("unlimited") {
            return Ok(Workers::Unlimited);
        }
        let count = |v: &str| match v.parse::<usize>() {
            Ok(n) if n >= 1 => Ok(n),
            _ => Err(format!(
                "--workers wants a number >= 1, `auto`, `auto:N` or `unlimited`, got `{s}`"
            )),
        };
        match s.strip_prefix("auto") {
            Some("") => Ok(Workers::Auto {
                max: DEFAULT_AUTO_MAX,
            }),
            Some(rest) => match rest.strip_prefix(':') {
                Some(n) => count(n).map(|max| Workers::Auto { max }),
                None => count(s).map(Workers::Fixed),
            },
            None => count(s).map(Workers::Fixed),
        }
    }

    /// The configured session-count ceiling, if any.
    pub fn max(self) -> Option<usize> {
        match self {
            Workers::Fixed(n) | Workers::Auto { max: n } => Some(n),
            Workers::Unlimited => None,
        }
    }
}

impl fmt::Display for Workers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Workers::Fixed(n) => write!(f, "{n}"),
            Workers::Auto { max } => write!(f, "auto:{max}"),
            Workers::Unlimited => f.write_str("unlimited"),
        }
    }
}

/// Parses a `--reserve` size: `1500M`, `2G`, `2GiB`, `512mb`, `1073741824` (binary units,
/// case-insensitive).
pub fn parse_size(s: &str) -> Result<u64, String> {
    let bad = || format!("--reserve wants a size like 1500M or 2G, got `{s}`");
    let upper = s.trim().to_ascii_uppercase();
    let unitless = upper
        .strip_suffix("IB")
        .or_else(|| upper.strip_suffix('B'))
        .unwrap_or(&upper);
    let end = unitless
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(unitless.len());
    let (digits, unit) = unitless.split_at(end);
    // A `B`/`iB` suffix needs a unit letter before it: `4IB` and `4B` are not sizes.
    if digits.is_empty() || (unit.is_empty() && unitless.len() != upper.len()) {
        return Err(bad());
    }
    let mult = match unit {
        "" => 1,
        "K" => KIB,
        "M" => MIB,
        "G" => GIB,
        "T" => GIB * KIB,
        _ => return Err(bad()),
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .ok_or_else(bad)
}

/// A byte count for log lines: `512M`, `1.5G`.
pub fn human_size(n: u64) -> String {
    if n >= GIB {
        let tenths = (n as u128 * 10 + GIB as u128 / 2) / GIB as u128;
        if tenths.is_multiple_of(10) {
            format!("{}G", tenths / 10)
        } else {
            format!("{}.{}G", tenths / 10, tenths % 10)
        }
    } else {
        format!("{}M", n.div_ceil(MIB))
    }
}

/// What `decide` looks at, sampled by the runner each tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inputs {
    /// `None` when the probe failed: no memory gate, no step-down.
    pub mem: Option<MemInfo>,
    /// The floor kept free for the machine.
    pub reserve: u64,
    /// Expected memory of one session ([`SessionMem::bytes`]).
    pub per_session: u64,
    pub cpus: usize,
    /// Claimable tasks.
    pub ready: usize,
    /// Sessions this run has running now.
    pub active: usize,
    /// Open sessions of the other live runs on the machine (every board).
    pub others: usize,
    /// Open sessions of live runs, this one included, younger than [`WARMUP`]: their memory
    /// does not show in `available` yet.
    pub warming: usize,
}

impl Inputs {
    /// Whether available memory is below the floor (the runner warns when it starts a first
    /// session anyway).
    pub fn below_floor(&self) -> bool {
        self.mem.is_some_and(|m| m.available < self.reserve)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// This many more sessions may start now (0 when at the limit).
    Claim(usize),
    /// More sessions are wanted but memory prevents them. The reason is stable while the
    /// inputs that caused it are, so the runner can log it once per change.
    Wait(String),
    /// Memory is critically low: stop the newest session.
    StepDown(String),
}

/// How many more sessions may start now.
pub fn decide(w: Workers, i: &Inputs) -> Decision {
    let floor = i.reserve;
    let critical = i.reserve / 2;
    let per_session = i.per_session.max(1);

    if let Some(m) = i.mem.filter(|m| m.available < critical && i.active >= 2) {
        return Decision::StepDown(format!(
            "low memory: {} free, below {} (half the reserve)",
            human_size(m.available),
            human_size(critical)
        ));
    }

    // This run's share of a machine-wide auto cap; `None` when every slot is taken elsewhere.
    let share = |cap: usize| match cap.saturating_sub(i.others) {
        0 if i.others > 0 => None,
        n => Some(n),
    };
    let slot_wait = || {
        if i.ready == 0 {
            // Nothing to start: nothing to wait for.
            return Decision::Claim(0);
        }
        Decision::Wait(format!(
            "waiting for a slot: {} sessions run on other boards",
            i.others
        ))
    };

    let Some(m) = i.mem else {
        let limit = match w {
            Workers::Fixed(n) => n,
            Workers::Auto { max } => match share(max.min(UNKNOWN_MEM_WORKERS)) {
                Some(n) => n,
                None => return slot_wait(),
            },
            Workers::Unlimited => return Decision::Claim(i.ready),
        };
        return Decision::Claim(limit.saturating_sub(i.active));
    };
    // Sessions still warming up are charged before their memory shows.
    let available = m
        .available
        .saturating_sub(per_session.saturating_mul(i.warming as u64));

    // The limit without its memory term: what would start if memory were plentiful.
    let (unbounded, by_mem) = match w {
        Workers::Fixed(n) => (n, usize::MAX),
        Workers::Auto { max } => {
            let Some(share) = share(max.min(i.cpus / 2)) else {
                return slot_wait();
            };
            let by_mem = (available.saturating_sub(floor) / per_session).saturating_add(1);
            let mut limit = share.min(i.ready.saturating_add(i.active));
            if i.others == 0 {
                limit = limit.max(1);
            }
            (limit, usize::try_from(by_mem).unwrap_or(usize::MAX))
        }
        // Free memory, after the warming charge, measures how many more sessions fit.
        Workers::Unlimited => (i.active.saturating_add(i.ready), usize::MAX),
    };
    if unbounded <= i.active {
        return Decision::Claim(0);
    }
    let want = unbounded.min(by_mem).max(1).saturating_sub(i.active);

    // Each new session needs `per_session` above the floor.
    let fit = available.saturating_sub(floor) / per_session;
    let mut fit = usize::try_from(fit).unwrap_or(usize::MAX);
    if i.active == 0 && i.others == 0 {
        fit = fit.max(1);
    }
    match want.min(fit) {
        0 => Decision::Wait(format!(
            "waiting for memory: a session needs {} free ({} reserve + {} per session)",
            human_size(floor.saturating_add(per_session)),
            human_size(floor),
            human_size(per_session)
        )),
        k => Decision::Claim(k),
    }
}

/// Minutes a task without an estimate weighs in [`order_ready`].
pub const DEFAULT_TASK_MINUTES: f64 = 15.0;

/// One task of the board, as [`order_ready`] sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChainTask {
    pub id: String,
    pub key: String,
    /// Task ids it depends on.
    pub depends_on: Vec<String>,
    /// Its estimate in minutes (the plan's most likely), when it has one.
    pub minutes: Option<f64>,
    /// Still to do: neither done nor cancelled.
    pub open: bool,
    /// Claimable now.
    pub ready: bool,
}

/// Whether `key` names a setup task (`setup`, `setup-db`, `setupWorkspace`): the work every
/// other task builds on, so it starts first.
pub fn is_setup(key: &str) -> bool {
    key.get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("setup"))
}

/// Each task's remaining chain weight: its own minutes (0 once it is closed) plus the heaviest
/// remaining chain of the open tasks that depend on it. A dependency cycle counts once.
pub fn chain_weights(tasks: &[ChainTask]) -> Vec<f64> {
    let index: std::collections::HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); tasks.len()];
    for (i, t) in tasks.iter().enumerate() {
        for d in &t.depends_on {
            if let Some(&j) = index.get(d.as_str()) {
                dependents[j].push(i);
            }
        }
    }
    // None: not computed; Some(None): on the stack.
    let mut memo: Vec<Option<Option<f64>>> = vec![None; tasks.len()];
    fn weigh(
        i: usize,
        tasks: &[ChainTask],
        dependents: &[Vec<usize>],
        memo: &mut [Option<Option<f64>>],
    ) -> f64 {
        match memo[i] {
            Some(Some(w)) => return w,
            Some(None) => return 0.0,
            None => {}
        }
        memo[i] = Some(None);
        let t = &tasks[i];
        let own = if t.open {
            t.minutes
                .filter(|m| m.is_finite() && *m > 0.0)
                .unwrap_or(DEFAULT_TASK_MINUTES)
        } else {
            0.0
        };
        let mut rest: f64 = 0.0;
        for &j in &dependents[i] {
            if tasks[j].open {
                rest = rest.max(weigh(j, tasks, dependents, memo));
            }
        }
        let w = own + rest;
        memo[i] = Some(Some(w));
        w
    }
    (0..tasks.len())
        .map(|i| weigh(i, tasks, &dependents, &mut memo))
        .collect()
}

/// The ready tasks' ids in the order to start them: setup tasks first, then the longest
/// remaining chain ([`chain_weights`]) first, board order among equals.
pub fn order_ready(tasks: &[ChainTask]) -> Vec<String> {
    let weights = chain_weights(tasks);
    let mut ready: Vec<usize> = (0..tasks.len()).filter(|&i| tasks[i].ready).collect();
    ready.sort_by(|&a, &b| {
        is_setup(&tasks[b].key)
            .cmp(&is_setup(&tasks[a].key))
            .then(weights[b].total_cmp(&weights[a]))
    });
    ready.into_iter().map(|i| tasks[i].id.clone()).collect()
}

/// The `meta` key holding [`SessionMem`] across runs.
pub const SESSION_MEM_KEY: &str = "runner.sessionMem";
/// Seed with no stored value.
pub const SESSION_MEM_SEED: u64 = GIB;
pub const SESSION_MEM_MIN: u64 = 256 * MIB;
/// The most one session is charged. The estimate is the tree's peak committed memory (a build's
/// short link spike included), which overstates what a session holds most of its life; the
/// step-down still stops the newest session if memory really runs low.
pub const SESSION_MEM_MAX: u64 = 3 * GIB;
/// Weight of a new reading in the exponential mean.
const ALPHA: f64 = 0.3;

/// Expected memory of one session: an exponential mean of observed session peaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionMem(u64);

impl SessionMem {
    /// Seeds from the stored `meta` value (bytes); missing or malformed seeds 1 GiB.
    pub fn from_meta(stored: Option<&str>) -> Self {
        let seed = stored
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(SESSION_MEM_SEED);
        SessionMem(clamp(seed))
    }

    /// Folds in an ended session's peak; `None` (no reading) changes nothing.
    pub fn observe(&mut self, peak: Option<u64>) {
        if let Some(p) = peak {
            let mean = ALPHA * p as f64 + (1.0 - ALPHA) * self.0 as f64;
            self.0 = clamp(mean.round() as u64);
        }
    }

    pub fn bytes(self) -> u64 {
        self.0
    }

    /// The value to write back under [`SESSION_MEM_KEY`].
    pub fn to_meta(self) -> String {
        self.0.to_string()
    }
}

fn clamp(n: u64) -> u64 {
    n.clamp(SESSION_MEM_MIN, SESSION_MEM_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = GIB;
    const M: u64 = MIB;

    fn mem(available: u64) -> Option<MemInfo> {
        Some(MemInfo {
            available,
            total: 16 * G,
        })
    }

    /// 2 GiB reserve, 1 GiB per session, 16 CPUs, plenty ready, nothing running.
    fn base() -> Inputs {
        Inputs {
            mem: mem(12 * G),
            reserve: 2 * G,
            per_session: G,
            cpus: 16,
            ready: 10,
            active: 0,
            others: 0,
            warming: 0,
        }
    }

    fn auto(max: usize) -> Workers {
        Workers::Auto { max }
    }

    #[test]
    fn parses_workers() {
        let ok = [
            ("1", Workers::Fixed(1)),
            ("2", Workers::Fixed(2)),
            (" 12 ", Workers::Fixed(12)),
            ("auto", auto(4)),
            ("auto:1", auto(1)),
            ("auto:8", auto(8)),
            (" Unlimited ", Workers::Unlimited),
        ];
        for (s, want) in ok {
            assert_eq!(Workers::parse(s), Ok(want), "{s:?}");
        }
        let bad = ",0,-1,two,auto:,auto:0,auto:x,autox,auto 3,1.5";
        for s in bad.split(',') {
            assert!(Workers::parse(s).is_err(), "{s:?} should be refused");
        }
        assert_eq!(Workers::Fixed(3).max(), Some(3));
        assert_eq!(auto(6).max(), Some(6));
        assert_eq!(Workers::Unlimited.max(), None);
        assert_eq!(Workers::Unlimited.to_string(), "unlimited");
        assert_eq!(auto(6).to_string(), "auto:6");
        assert_eq!(Workers::parse(&auto(6).to_string()), Ok(auto(6)));
    }

    #[test]
    fn parses_sizes() {
        let ok = [
            ("1500M", 1500 * M),
            ("2G", 2 * G),
            ("2g", 2 * G),
            ("2GB", 2 * G),
            ("2GiB", 2 * G),
            ("512mb", 512 * M),
            ("64K", 64 * KIB),
            ("1T", 1024 * G),
            ("1073741824", G),
            ("0", 0),
        ];
        for (s, want) in ok {
            assert_eq!(parse_size(s), Ok(want), "{s:?}");
        }
        let bad = ",G,2X,2GG,1.5G,-1G,4B,4iB,99999999999T";
        for s in bad.split(',') {
            assert!(parse_size(s).is_err(), "{s:?} should be refused");
        }
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(human_size(512 * M), "512M");
        assert_eq!(human_size(G), "1G");
        assert_eq!(human_size(G + G / 2), "1.5G");
        assert_eq!(human_size(0), "0M");
    }

    #[test]
    fn decides() {
        use Decision::Claim;
        let i = base();
        // (case, workers, inputs, expected)
        let rows: Vec<(&str, Workers, Inputs, Decision)> = vec![
            ("fixed claims up to n", Workers::Fixed(3), i, Claim(3)),
            (
                "fixed counts active",
                Workers::Fixed(3),
                Inputs { active: 2, ..i },
                Claim(1),
            ),
            (
                "fixed at limit",
                Workers::Fixed(2),
                Inputs { active: 2, ..i },
                Claim(0),
            ),
            (
                "fixed ignores ready and cpus",
                Workers::Fixed(3),
                Inputs {
                    ready: 1,
                    cpus: 1,
                    ..i
                },
                Claim(3),
            ),
            (
                "fixed, unknown memory: no gate",
                Workers::Fixed(5),
                Inputs { mem: None, ..i },
                Claim(5),
            ),
            ("auto capped by max", auto(4), i, Claim(4)),
            (
                "auto, unknown memory: at most 2",
                auto(4),
                Inputs { mem: None, ..i },
                Claim(2),
            ),
            (
                "auto, unknown memory, max 1",
                auto(1),
                Inputs { mem: None, ..i },
                Claim(1),
            ),
            (
                "auto cpu-limited",
                auto(8),
                Inputs { cpus: 6, ..i },
                Claim(3),
            ),
            (
                "auto, one cpu still runs one",
                auto(8),
                Inputs { cpus: 1, ..i },
                Claim(1),
            ),
            (
                "auto ready-limited",
                auto(8),
                Inputs { ready: 2, ..i },
                Claim(2),
            ),
            (
                "auto ready-limited counts active",
                auto(8),
                Inputs {
                    ready: 1,
                    active: 2,
                    ..i
                },
                Claim(1),
            ),
            (
                "auto, nothing ready",
                auto(8),
                Inputs { ready: 0, ..i },
                Claim(1),
            ),
            (
                // 1 + (5G - 2G) / 1G = 4 by the limit, 3 fit above the floor.
                "auto memory-limited",
                auto(8),
                Inputs {
                    mem: mem(5 * G),
                    ..i
                },
                Claim(3),
            ),
            (
                "auto at limit",
                auto(4),
                Inputs { active: 4, ..i },
                Claim(0),
            ),
            (
                "first session below floor allowed",
                auto(4),
                Inputs { mem: mem(G), ..i },
                Claim(1),
            ),
            (
                "first session below floor allowed, fixed",
                Workers::Fixed(4),
                Inputs { mem: mem(G), ..i },
                Claim(1),
            ),
            (
                "gate allows exactly floor + per_session",
                Workers::Fixed(4),
                Inputs {
                    mem: mem(3 * G),
                    active: 1,
                    ..i
                },
                Claim(1),
            ),
            (
                "step-down needs two active",
                Workers::Fixed(4),
                Inputs {
                    mem: mem(G - 1),
                    active: 1,
                    ..i
                },
                wait(),
            ),
            (
                "at critical is not a step-down",
                Workers::Fixed(4),
                Inputs {
                    mem: mem(G),
                    active: 2,
                    ..i
                },
                wait(),
            ),
            (
                "unknown memory never steps down",
                Workers::Fixed(4),
                Inputs {
                    mem: None,
                    active: 3,
                    ..i
                },
                Claim(1),
            ),
        ];
        for (case, w, inputs, want) in rows {
            assert_eq!(decide(w, &inputs), want, "{case}");
        }
    }

    fn wait() -> Decision {
        Decision::Wait(
            "waiting for memory: a session needs 3G free (2G reserve + 1G per session)".into(),
        )
    }

    #[test]
    fn waits_for_memory() {
        let i = Inputs {
            mem: mem(3 * G - 1),
            active: 1,
            ..base()
        };
        for w in [Workers::Fixed(4), auto(4), Workers::Unlimited] {
            assert_eq!(decide(w, &i), wait(), "{w}");
        }
        // The reason does not change while only available memory moves.
        let lower = Inputs {
            mem: mem(2 * G),
            ..i
        };
        assert_eq!(decide(Workers::Fixed(4), &lower), wait());
        // At the limit there is nothing to wait for.
        let full = Inputs { active: 4, ..i };
        assert_eq!(decide(Workers::Fixed(4), &full), Decision::Claim(0));
    }

    #[test]
    fn steps_down_below_critical() {
        let i = Inputs {
            mem: mem(G - 1),
            active: 2,
            ..base()
        };
        for w in [
            Workers::Fixed(4),
            auto(4),
            Workers::Fixed(2),
            Workers::Unlimited,
        ] {
            match decide(w, &i) {
                Decision::StepDown(r) => assert!(r.contains("low memory"), "{r}"),
                other => panic!("{w}: expected a step-down, got {other:?}"),
            }
        }
    }

    #[test]
    fn below_floor_flags_the_warning() {
        let with = |m| Inputs { mem: m, ..base() };
        assert!(with(mem(G)).below_floor());
        assert!(!with(mem(2 * G)).below_floor());
        assert!(!with(None).below_floor());
    }

    #[test]
    fn zero_per_session_does_not_divide_by_zero() {
        let i = Inputs {
            per_session: 0,
            ..base()
        };
        assert_eq!(decide(auto(4), &i), Decision::Claim(4));
    }

    /// The defaults of the machine-wide cases: 2 GiB reserve, 1 GiB per session, 8 CPUs.
    fn machine(available: Option<u64>, ready: usize, others: usize) -> Inputs {
        Inputs {
            mem: available.and_then(mem),
            reserve: 2 * G,
            per_session: G,
            cpus: 8,
            ready,
            active: 0,
            others,
            warming: 0,
        }
    }

    fn assert_wait(d: Decision, part: &str) {
        match d {
            Decision::Wait(r) => assert!(r.contains(part), "{r}"),
            other => panic!("expected a wait containing {part:?}, got {other:?}"),
        }
    }

    #[test]
    fn auto_cap_counts_other_boards() {
        let i = machine(Some(12 * G), 5, 3);
        assert_eq!(decide(auto(4), &i), Decision::Claim(1));
    }

    #[test]
    fn other_boards_at_cap_wait() {
        let i = machine(Some(12 * G), 5, 4);
        assert_wait(decide(auto(4), &i), "4 sessions run on other boards");
    }

    #[test]
    fn floor_bypass_needs_an_idle_machine() {
        let i = machine(Some(G), 2, 1);
        assert_wait(decide(auto(4), &i), "waiting for memory");
        let idle = Inputs { others: 0, ..i };
        assert_eq!(decide(auto(4), &idle), Decision::Claim(1));
    }

    #[test]
    fn warming_sessions_reserve_memory() {
        let i = Inputs {
            warming: 1,
            ..machine(Some(4 * G + G / 2), 3, 0)
        };
        assert_eq!(decide(auto(3), &i), Decision::Claim(1));
        let cold = Inputs { warming: 0, ..i };
        assert_eq!(decide(auto(3), &cold), Decision::Claim(2));
    }

    #[test]
    fn fixed_ignores_other_boards_in_its_limit() {
        let i = machine(Some(12 * G), 3, 5);
        assert_eq!(decide(Workers::Fixed(3), &i), Decision::Claim(3));
    }

    #[test]
    fn auto_eight_respects_ready_tasks_cpu_sharing_and_memory() {
        let i = Inputs {
            ready: 12,
            cpus: 24,
            ..base()
        };
        assert_eq!(decide(auto(8), &i), Decision::Claim(8));
        for ready in [1, 3] {
            assert_eq!(
                decide(auto(8), &Inputs { ready, ..i }),
                Decision::Claim(ready)
            );
        }
        assert_eq!(
            decide(
                auto(8),
                &Inputs {
                    mem: mem(7 * G),
                    ..i
                }
            ),
            Decision::Claim(5)
        );
        assert_eq!(
            decide(
                auto(8),
                &Inputs {
                    cpus: 8,
                    others: 2,
                    ..i
                }
            ),
            Decision::Claim(2)
        );
    }

    #[test]
    fn unlimited_is_bounded_by_ready_work_and_memory_after_warmup() {
        let w = Workers::Unlimited;
        let i = Inputs {
            ready: 10,
            cpus: 2,
            others: 2,
            ..base()
        };
        assert_eq!(decide(w, &i), Decision::Claim(10));
        assert_eq!(decide(w, &Inputs { ready: 0, ..i }), Decision::Claim(0));
        assert_eq!(
            decide(
                w,
                &Inputs {
                    ready: 3,
                    active: 2,
                    ..i
                }
            ),
            Decision::Claim(3)
        );
        assert_eq!(
            decide(
                w,
                &Inputs {
                    mem: mem(7 * G),
                    active: 2,
                    warming: 2,
                    ..i
                }
            ),
            Decision::Claim(3)
        );
        assert_eq!(
            decide(
                w,
                &Inputs {
                    mem: None,
                    active: 2,
                    ..i
                }
            ),
            Decision::Claim(10)
        );
        let low = Inputs { mem: mem(G), ..i };
        assert_wait(decide(w, &low), "waiting for memory");
        assert_eq!(decide(w, &Inputs { others: 0, ..low }), Decision::Claim(1));
    }

    #[test]
    fn unknown_memory_cap_counts_other_boards() {
        let i = machine(None, 3, 1);
        assert_eq!(decide(auto(4), &i), Decision::Claim(1));
    }

    #[test]
    fn session_mem_seeds() {
        assert_eq!(SessionMem::from_meta(None).bytes(), G);
        assert_eq!(SessionMem::from_meta(Some("junk")).bytes(), G);
        assert_eq!(SessionMem::from_meta(Some("2147483648")).bytes(), 2 * G);
        assert_eq!(SessionMem::from_meta(Some("1")).bytes(), 256 * M);
        assert_eq!(
            SessionMem::from_meta(Some(&u64::MAX.to_string())).bytes(),
            3 * G
        );
        let s = SessionMem::from_meta(Some("1610612736"));
        assert_eq!(SessionMem::from_meta(Some(&s.to_meta())), s);
    }

    #[test]
    fn step_down_wait_grows_while_memory_stays_short() {
        let base = Duration::from_secs(60);
        let mut w = StepDownWait::default();
        let mut now = Instant::now();
        assert!(!w.holds(now, 2), "no step-down yet");
        // A session stopped again about four minutes after each restart.
        let mut waits = Vec::new();
        for _ in 0..6 {
            let wait = w.record(now, base);
            waits.push(wait.as_secs() / 60);
            assert!(w.holds(now + wait - Duration::from_secs(1), 1));
            assert!(!w.holds(now + wait, 1));
            now += wait + Duration::from_secs(240);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 16]);
    }

    #[test]
    fn step_down_wait_starts_over_after_calm_and_never_holds_an_idle_run() {
        let base = Duration::from_secs(60);
        let mut w = StepDownWait::default();
        let t0 = Instant::now();
        w.record(t0, base);
        assert_eq!(w.record(t0 + base, base), base * 2);
        assert!(w.holds(t0 + base, 1));
        assert!(!w.holds(t0 + base, 0), "nothing runs: start one session");
        let calm = t0 + base * 3 + STEP_DOWN_CALM;
        assert_eq!(w.record(calm, base), base);
    }

    #[test]
    fn session_mem_ema_and_clamp() {
        let mut s = SessionMem::from_meta(None);
        s.observe(None);
        assert_eq!(s.bytes(), G);
        // 0.3 * 2G + 0.7 * 1G = 1.3G.
        s.observe(Some(2 * G));
        assert_eq!(s.bytes(), (1.3 * G as f64).round() as u64);
        // Huge readings clamp to the ceiling, tiny ones to the floor.
        for _ in 0..50 {
            s.observe(Some(64 * G));
        }
        assert_eq!(s.bytes(), 3 * G);
        for _ in 0..50 {
            s.observe(Some(0));
        }
        assert_eq!(s.bytes(), 256 * M);
    }
}
