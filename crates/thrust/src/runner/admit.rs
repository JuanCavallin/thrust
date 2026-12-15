//! Admission policy: how many sessions may start now (runner resilience spec §2). Pure: the
//! runner supplies live [`Inputs`] and acts on the [`Decision`].
//!
//! - `floor = reserve` (default [`DEFAULT_RESERVE`]); `critical = reserve / 2`.
//! - Limit: `Fixed(n)` is n. `Auto { max }` is `max(1, min(max, cpus / 2, ready + active,
//!   1 + (available - floor) / per_session))` with known memory, `min(max, 2)` without.
//! - Memory gate (both modes): each more session needs `per_session` above the floor. With
//!   nothing active the first session is always allowed, so a board makes progress.
//! - `StepDown` when `available < critical` and at least two sessions run.

// The runner wires this in separately; until then only the tests use it.
#![allow(dead_code)]

use std::fmt;

use crate::proc::MemInfo;

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Memory kept free for the rest of the machine when `--reserve`/`THRUST_RUN_RESERVE` is unset.
pub const DEFAULT_RESERVE: u64 = 2 * GIB;
/// `--workers auto` without a number.
pub const DEFAULT_AUTO_MAX: usize = 4;
/// Workers allowed with unknown memory in auto mode.
const UNKNOWN_MEM_WORKERS: usize = 2;

/// `--workers N | auto | auto:N`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workers {
    Fixed(usize),
    Auto { max: usize },
}

impl Workers {
    /// Parses `N`, `auto` or `auto:N`; N is at least 1.
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let count = |v: &str| match v.parse::<usize>() {
            Ok(n) if n >= 1 => Ok(n),
            _ => Err(format!(
                "--workers wants a number >= 1, `auto` or `auto:N`, got `{s}`"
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

    /// The most sessions this setting ever runs at once (what `runs.workers` stores).
    pub fn max(self) -> usize {
        match self {
            Workers::Fixed(n) | Workers::Auto { max: n } => n,
        }
    }
}

impl fmt::Display for Workers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Workers::Fixed(n) => write!(f, "{n}"),
            Workers::Auto { max } => write!(f, "auto:{max}"),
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
    /// Sessions running now.
    pub active: usize,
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

    let Some(m) = i.mem else {
        let limit = match w {
            Workers::Fixed(n) => n,
            Workers::Auto { max } => max.min(UNKNOWN_MEM_WORKERS),
        };
        return Decision::Claim(limit.saturating_sub(i.active));
    };

    // The limit without its memory term: what would start if memory were plentiful.
    let (unbounded, by_mem) = match w {
        Workers::Fixed(n) => (n, usize::MAX),
        Workers::Auto { max } => {
            let by_mem = 1 + m.available.saturating_sub(floor) / per_session;
            let others = max.min(i.cpus / 2).min(i.ready.saturating_add(i.active));
            (others.max(1), usize::try_from(by_mem).unwrap_or(usize::MAX))
        }
    };
    if unbounded <= i.active {
        return Decision::Claim(0);
    }
    let want = unbounded.min(by_mem).max(1).saturating_sub(i.active);

    // Each new session needs `per_session` above the floor.
    let fit = m.available.saturating_sub(floor) / per_session;
    let mut fit = usize::try_from(fit).unwrap_or(usize::MAX);
    if i.active == 0 {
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

/// The `meta` key holding [`SessionMem`] across runs.
pub const SESSION_MEM_KEY: &str = "runner.sessionMem";
/// Seed with no stored value.
pub const SESSION_MEM_SEED: u64 = GIB;
pub const SESSION_MEM_MIN: u64 = 256 * MIB;
pub const SESSION_MEM_MAX: u64 = 8 * GIB;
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
        ];
        for (s, want) in ok {
            assert_eq!(Workers::parse(s), Ok(want), "{s:?}");
        }
        let bad = ",0,-1,two,auto:,auto:0,auto:x,autox,auto 3,1.5";
        for s in bad.split(',') {
            assert!(Workers::parse(s).is_err(), "{s:?} should be refused");
        }
        assert_eq!(Workers::Fixed(3).max(), 3);
        assert_eq!(auto(6).max(), 6);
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
        for w in [Workers::Fixed(4), auto(4)] {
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
        for w in [Workers::Fixed(4), auto(4), Workers::Fixed(2)] {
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

    #[test]
    fn session_mem_seeds() {
        assert_eq!(SessionMem::from_meta(None).bytes(), G);
        assert_eq!(SessionMem::from_meta(Some("junk")).bytes(), G);
        assert_eq!(SessionMem::from_meta(Some("2147483648")).bytes(), 2 * G);
        assert_eq!(SessionMem::from_meta(Some("1")).bytes(), 256 * M);
        assert_eq!(
            SessionMem::from_meta(Some(&u64::MAX.to_string())).bytes(),
            8 * G
        );
        let s = SessionMem::from_meta(Some("1610612736"));
        assert_eq!(SessionMem::from_meta(Some(&s.to_meta())), s);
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
        assert_eq!(s.bytes(), 8 * G);
        for _ in 0..50 {
            s.observe(Some(0));
        }
        assert_eq!(s.bytes(), 256 * M);
    }
}
