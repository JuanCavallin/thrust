//! Plan-limit detection for the `claude` CLI, ported from the TS `planLimit.ts`.
//!
//! The CLI reports "you are out of plan" as text, in formats that change between versions. This
//! recognises the formats seen so far and extracts the reset time when one is given. Anything
//! unrecognised is `None`; the runner keeps the session's raw tail so new formats can be added.
//! A detection without a reset time is still a plan limit: the runner pauses for a default
//! backoff and probes again. An expired login is detected the same way, so the board pauses
//! until someone signs in again instead of failing tasks.
//!
//! It also holds the runner's per-session limits (pure; the runner applies them each tick):
//!
//! - The turn cap ([`turn_cap`]): [`TURNS_PER_MINUTE`] per minute of the task's calibrated high
//!   estimate, within [`MIN_TURNS`]..=[`MAX_TURNS`], plus one spare turn per Stop block the
//!   stop check may make. `--turn-cap` is the cap of a task without an estimate and a ceiling
//!   for one with it. The runner extends it once for a task that ran out of turns while making
//!   progress ([`Tally`], new commits).
//! - Hard caps ([`SessionCaps`], [`over_cap`]): [`MAX_SESSION_TOKENS`] cost-weighted tokens
//!   ([`weighted_tokens`]) or [`MAX_SESSION_TOOL_CALLS`] tool calls end a session.
//! - Wind-down ([`wind_down`]): at [`WIND_DOWN_AT`] of a session's time, turns or tokens, or
//!   [`WINDOW_WIND_DOWN_AT`] of the plan window ([`plan_window`], read from every
//!   `rate_limit_event`), the worker is asked once to stop starting work and write a handoff.
//!   Above [`WINDOW_CLOSED_AT`] of the plan window the runner admits no new sessions.

use std::sync::LazyLock;
use std::time::Duration;

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

use super::pattern::{Pattern, group};

/// What a detected limit stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitScope {
    /// The whole plan is out.
    Provider,
    /// Only the model in use is out (Codex "usage limit for <model>. Switch to another model").
    Model,
}

/// Which CLI's wording matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    Claude,
    Codex,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanLimit {
    /// When the limit resets, if the message says (or a generic 429's default backoff).
    pub reset_at: Option<Timestamp>,
    pub scope: LimitScope,
    pub source: LimitSource,
    /// The matched line without its machine part (`|<epoch>`), at most 300 chars, for people.
    pub message: String,
}

/// Default backoff for a generic 429 that carries no reset time.
pub const GENERIC_RATE_LIMIT_BACKOFF: SignedDuration = SignedDuration::from_mins(5);

/// Detects a plan limit in CLI output at the current time, local wall clock for zone-less
/// reset times.
pub fn detect(text: &str) -> Option<PlanLimit> {
    detect_at(text, crate::clock::Clock::now(), &TimeZone::system())
}

/// [`detect`] with an explicit `now` and local zone `tz`.
pub fn detect_at(text: &str, now: Timestamp, tz: &TimeZone) -> Option<PlanLimit> {
    if text.is_empty() {
        return None;
    }
    let bounded = window(text);
    let text = bounded.as_ref();
    let p = &*PATTERNS;
    let line = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .find(|l| {
            p.claude
                .iter()
                .chain(&p.codex)
                .chain(&p.generic)
                .any(|r| r.is_match(l))
        })?;
    let source = if p.codex.iter().any(|r| r.is_match(line)) {
        LimitSource::Codex
    } else if p.claude.iter().any(|r| r.is_match(line)) {
        LimitSource::Claude
    } else {
        LimitSource::Unknown
    };
    let mut reset_at = parse_reset(line, now, tz).or_else(|| parse_reset(text, now, tz));
    if reset_at.is_none() && source == LimitSource::Unknown {
        reset_at = now.checked_add(GENERIC_RATE_LIMIT_BACKOFF).ok();
    }
    // The machine part (`|<epoch>`) is parsed above; people see the words.
    let words = match p.epoch.captures(line).and_then(|c| c[0]) {
        Some((a, b)) => format!("{}{}", &line[..a], &line[b..]),
        None => line.to_owned(),
    };
    Some(PlanLimit {
        reset_at,
        scope: if p.model_scoped.is_match(text) {
            LimitScope::Model
        } else {
            LimitScope::Provider
        },
        source,
        message: words.trim().chars().take(300).collect(),
    })
}

/// Bytes of text [`detect_at`] reads: the first and last half of this. Limit messages sit at
/// the start or end of what the CLI printed; this bounds the matcher on huge outputs.
pub const DETECT_WINDOW: usize = 64 * 1024;

fn window(text: &str) -> std::borrow::Cow<'_, str> {
    if text.len() <= DETECT_WINDOW {
        return text.into();
    }
    let half = DETECT_WINDOW / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n{}", &text[..head], &text[tail..]).into()
}

/// A structured rate-limit event from the JSON stream
/// (`{type: 'rate_limit_event', rate_limit_info: {status: 'rejected', resetsAt}}`). Only a
/// rejection is a limit; warnings are ignored.
pub fn detect_event(event: &Value) -> Option<PlanLimit> {
    let e = event.as_object()?;
    let ty = e.get("type").and_then(Value::as_str).unwrap_or("");
    if !ty.to_ascii_lowercase().contains("rate_limit") {
        return None;
    }
    let present = |v: &Value, k: &str| v.get(k).filter(|x| !x.is_null()).cloned();
    let info = present(event, "rate_limit_info")
        .or_else(|| present(event, "rateLimitInfo"))
        .unwrap_or_else(|| event.clone());
    let status = match info.get("status") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    let lower = status.to_ascii_lowercase();
    if !["rejected", "exceeded", "blocked"]
        .iter()
        .any(|w| lower.contains(w))
    {
        return None;
    }
    let reset_at = reset_of(&info);
    Some(PlanLimit {
        reset_at,
        scope: LimitScope::Provider,
        source: LimitSource::Claude,
        message: format!("{ty}: {status}"),
    })
}

/// The reset an object states (`resetsAt`, `resets_at` or `resetAt`; epoch seconds, or
/// milliseconds from 1e12 up).
fn reset_of(v: &Value) -> Option<Timestamp> {
    let n = ["resetsAt", "resets_at", "resetAt"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_f64))?;
    let ms = if n < 1e12 { n * 1000.0 } else { n };
    Timestamp::from_millisecond(ms as i64).ok()
}

/// How full the plan's usage window is, from a `rate_limit_event`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanWindow {
    /// The fullest window's utilization, 0.0..=1.0 (1.0 is the limit).
    pub utilization: f64,
    /// When that window resets, when the event says.
    pub resets_at: Option<Timestamp>,
}

/// The plan window a `rate_limit_event` reports, whatever its status: the largest utilization
/// of the info's own (`utilization`) and of each of its `unifiedWindows`, with that window's
/// reset. A utilization above 2 is read as a percentage. `None` for other events and for an
/// event without a utilization.
pub fn plan_window(event: &Value) -> Option<PlanWindow> {
    let ty = event.get("type").and_then(Value::as_str)?;
    if !ty.to_ascii_lowercase().contains("rate_limit") {
        return None;
    }
    let info = ["rate_limit_info", "rateLimitInfo"]
        .iter()
        .find_map(|k| event.get(*k).filter(|v| v.is_object()))
        .unwrap_or(event);
    let read = |w: &Value| {
        let u = w.get("utilization").and_then(Value::as_f64)?;
        let u = if u > 2.0 { u / 100.0 } else { u };
        u.is_finite().then(|| PlanWindow {
            utilization: u.max(0.0),
            resets_at: reset_of(w),
        })
    };
    let windows = info
        .get("unifiedWindows")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|m| m.values());
    std::iter::once(info)
        .chain(windows)
        .filter_map(read)
        .max_by(|a, b| a.utilization.total_cmp(&b.utilization))
}

// ---- session limits

/// Turns per minute of a task's high estimate (D8).
pub const TURNS_PER_MINUTE: f64 = 3.0;
/// The fewest and most turns an estimate gives a session (before its spare turns).
pub const MIN_TURNS: u32 = 30;
pub const MAX_TURNS: u32 = 400;
/// Cost-weighted tokens ([`weighted_tokens`]) a session may spend.
pub const MAX_SESSION_TOKENS: u64 = 3_000_000;
/// Tool calls a session may make.
pub const MAX_SESSION_TOOL_CALLS: u64 = 300;
/// The share of a session's time, turns or tokens at which its worker is asked to wind down.
pub const WIND_DOWN_AT: f64 = 0.85;
/// The plan window's utilization at which every worker is asked to wind down.
pub const WINDOW_WIND_DOWN_AT: f64 = thrust_core::executor::LOW_USAGE;
/// Above this plan-window utilization the runner admits no new sessions.
pub const WINDOW_CLOSED_AT: f64 = thrust_core::executor::LOW_USAGE;
/// End codes of a session stopped by a hard cap.
pub const TOKEN_CAP: &str = "TOKEN_CAP";
pub const TOOL_CAP: &str = "TOOL_CAP";

/// A session's `--max-turns`: [`TURNS_PER_MINUTE`] per minute of `high_minutes`, within
/// [`MIN_TURNS`]..=[`MAX_TURNS`], plus `stop_blocks` spare turns (each Stop block costs a turn),
/// at most `flag`. Without an estimate, `flag` alone (`None`: no cap).
pub fn turn_cap(high_minutes: Option<f64>, flag: Option<u32>, stop_blocks: u32) -> Option<u32> {
    let Some(min) = high_minutes.filter(|m| m.is_finite() && *m > 0.0) else {
        return flag;
    };
    let base = (min * TURNS_PER_MINUTE)
        .ceil()
        .clamp(f64::from(MIN_TURNS), f64::from(MAX_TURNS)) as u32;
    let cap = base.saturating_add(stop_blocks);
    Some(flag.map_or(cap, |f| cap.min(f)))
}

/// Tokens weighted by their price relative to fresh input: output 5x, cache writes 1.25x,
/// cache reads 0.1x.
pub fn weighted_tokens(u: &super::claude::Usage) -> u64 {
    let w = u128::from(u.input) * 100
        + u128::from(u.output) * 500
        + u128::from(u.cache_creation) * 125
        + u128::from(u.cache_read) * 10;
    u64::try_from(w / 100).unwrap_or(u64::MAX)
}

/// The hard caps every session of a run has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionCaps {
    /// Cost-weighted tokens ([`weighted_tokens`]).
    pub tokens: u64,
    pub tool_calls: u64,
}

impl Default for SessionCaps {
    fn default() -> Self {
        SessionCaps {
            tokens: MAX_SESSION_TOKENS,
            tool_calls: MAX_SESSION_TOOL_CALLS,
        }
    }
}

/// What a running session has used, against its own limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionUse {
    pub active: Duration,
    pub budget: Duration,
    pub wall: Duration,
    pub wall_cap: Duration,
    /// Assistant turns so far.
    pub turns: u64,
    pub turn_cap: Option<u32>,
    /// Cost-weighted tokens so far.
    pub tokens: u64,
    pub tool_calls: u64,
}

/// The end code and detail of a session over a hard cap, if it is.
pub fn over_cap(u: &SessionUse, caps: &SessionCaps) -> Option<(&'static str, String)> {
    if u.tokens > caps.tokens {
        Some((
            TOKEN_CAP,
            format!(
                "token cap: {} cost-weighted tokens, over {}",
                u.tokens, caps.tokens
            ),
        ))
    } else if u.tool_calls > caps.tool_calls {
        Some((
            TOOL_CAP,
            format!(
                "tool-call cap: {} tool calls, over {}",
                u.tool_calls, caps.tool_calls
            ),
        ))
    } else {
        None
    }
}

fn share(used: f64, of: f64) -> f64 {
    if of > 0.0 { used / of } else { 0.0 }
}

/// Why the worker should wind down now, if it should: [`WIND_DOWN_AT`] of its time (active or
/// wall), turns or tokens, or [`WINDOW_WIND_DOWN_AT`] of the plan window (`window`).
pub fn wind_down(u: &SessionUse, caps: &SessionCaps, window: Option<f64>) -> Option<String> {
    let pct = |s: f64| (s * 100.0).round() as u64;
    let time = share(u.active.as_secs_f64(), u.budget.as_secs_f64())
        .max(share(u.wall.as_secs_f64(), u.wall_cap.as_secs_f64()));
    let turns = u
        .turn_cap
        .map_or(0.0, |c| share(u.turns as f64, f64::from(c)));
    let tokens = share(u.tokens as f64, caps.tokens as f64);
    if let Some(w) = window.filter(|w| *w >= WINDOW_WIND_DOWN_AT) {
        return Some(format!("the plan's usage window is {}% used", pct(w)));
    }
    [("time", time), ("turns", turns), ("tokens", tokens)]
        .into_iter()
        .find(|(_, s)| *s >= WIND_DOWN_AT)
        .map(|(what, s)| format!("this session has used {}% of its {what}", pct(s)))
}

/// The one inbox message a winding-down worker gets.
pub fn wind_down_message(reason: &str) -> String {
    format!(
        "thrust run: {reason}. Start no new work. Finish or commit the step you are on, write a \
         handoff to {}/handoff.md (what is done, what is left, the next step, the last test \
         tally), commit it, then stop.",
        thrust_core::setup::WORKER_DIR
    )
}

/// A test run's tally, as a tool's output states it (`23 passed; 1 failed`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub passed: u64,
    pub failed: u64,
}

impl Tally {
    /// Whether this tally is further along than `earlier`: more passing, or fewer failing.
    pub fn beats(&self, earlier: &Tally) -> bool {
        self.passed > earlier.passed || self.failed < earlier.failed
    }
}

/// The test tally in `text`: every `<n> passed|passing` and `<n> failed|failing|failures`
/// summed (cargo prints one line per test binary). `None` when it states neither.
pub fn test_tally(text: &str) -> Option<Tally> {
    let words: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut t = Tally::default();
    let mut any = false;
    for pair in words.windows(2) {
        let Ok(n) = pair[0].parse::<u64>() else {
            continue;
        };
        match pair[1].to_ascii_lowercase().as_str() {
            "passed" | "passing" => t.passed = t.passed.saturating_add(n),
            "failed" | "failing" | "failures" => t.failed = t.failed.saturating_add(n),
            _ => continue,
        }
        any = true;
    }
    any.then_some(t)
}

/// The reset time a limit message states, if any: an epoch after a pipe, a relative time, or a
/// wall-clock time (optionally with a date and an IANA zone; `tz` when none is named).
pub fn parse_reset(s: &str, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
    let p = &*PATTERNS;
    // "Claude AI usage limit reached|1717632000" (epoch seconds after a pipe)
    if let Some(c) = p.epoch.captures(s) {
        let n: i64 = group(s, &c, 1)?.parse().ok()?;
        return if n < 1_000_000_000_000 {
            Timestamp::from_second(n).ok()
        } else {
            Timestamp::from_millisecond(n).ok()
        };
    }

    // "try again in 2 days 3 hours 4 minutes" / "resets in 2h 15m"
    if let Some(c) = p.relative.captures(s) {
        let ms = parse_duration_ms(group(s, &c, 1).unwrap_or(""));
        if ms > 0.0 {
            let d = SignedDuration::try_from_secs_f64(ms / 1000.0).ok()?;
            return now.checked_add(d).ok();
        }
    }

    // "resets Oct 9 at 3pm (America/New_York)" / "resets 3:30pm" / "reset at 3pm" /
    // "try again at 3:05 PM" / "try again at Nov 17th, 2026 9:05 AM" (Codex, another day)
    let c = p.clock.captures(s)?;
    let num = |g: usize| group(s, &c, g).and_then(|v| v.parse::<i16>().ok());
    let mut hour = num(4)? % 12;
    if group(s, &c, 6)?.eq_ignore_ascii_case("p") {
        hour += 12;
    }
    let zone = match group(s, &c, 7) {
        Some(z) if z.eq_ignore_ascii_case("utc") => TimeZone::UTC,
        Some(z) => TimeZone::get(z).unwrap_or_else(|_| tz.clone()),
        None => tz.clone(),
    };
    zoned_clock(
        now,
        Clock {
            hour,
            minute: num(5).unwrap_or(0),
            month: group(s, &c, 1).and_then(month_number),
            day: num(2),
            year: num(3),
        },
        &zone,
    )
}

const MODEL_SCOPED: &str = r"usage limit for .+?\.\s+switch to another model";

const CLAUDE_PATTERNS: &[&str] = &[
    // An expired or revoked login stops every session the same way a usage limit does, so it
    // pauses the board until someone signs in again instead of failing tasks.
    r"failed to authenticate",
    r"run `claude auth login`",
    r"please run /login",
    r"claude ai usage limit reached",
    r"usage limit reached",
    r"\b(?:5-hour|five[- ]hour|weekly|opus weekly|session|daily)\s+limit reached\b",
    r"you(?:'|’)ve (?:hit|reached) your (?:usage )?limit",
    // The CLI names the window: "You've hit your 5-hour limit · resets 4:10am (America/New_York)".
    r"you(?:'|’)ve (?:hit|reached) your (?:5-hour|five[- ]hour|weekly|opus weekly|session|daily) limit",
    r"\blimit will reset at\b",
    r"out of (?:extra )?usage",
];

const CODEX_PATTERNS: &[&str] = &[
    r"you(?:'|’)ve hit your usage limit",
    r"your workspace is out of credits",
    r"you hit your spend cap",
    r"usage_limit_reached",
    r"rate limit reached for .*(?:chatgpt|plus|pro)",
];

const GENERIC_PATTERNS: &[&str] = &[r"\brate_limit_error\b", r"\b429\b.*\b(?:rate|limit)"];

const EPOCH: &str = r"\|\s*(\d{10,13})\b";
const RELATIVE: &str = r"(?:try again|resets?|available again)\s+in\s+([0-9dhms ,.a-z]+)";
const CLOCK: &str = r"(?:resets?|try again)(?:\s+(?:at|on))?\s+(?:([A-Z][a-z]{2,8})\s+(\d{1,2})(?:st|nd|rd|th)?(?:,?\s+(\d{4}))?(?:,?\s+at)?\s+)?(\d{1,2})(?::(\d{2}))?\s*([ap])\.?m\.?(?:\s*\(([A-Za-z_]+\/[A-Za-z_/]+|UTC)\))?";
const DURATION: &str =
    r"(\d+(?:\.\d+)?)\s*(d(?:ays?)?|h(?:ours?|rs?)?|m(?:in(?:ute)?s?)?|s(?:ec(?:ond)?s?)?)\b";

struct Patterns {
    claude: Vec<Pattern>,
    codex: Vec<Pattern>,
    generic: Vec<Pattern>,
    model_scoped: Pattern,
    epoch: Pattern,
    relative: Pattern,
    clock: Pattern,
    duration: Pattern,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let all = |ps: &[&str]| ps.iter().map(|p| Pattern::new(p)).collect();
    Patterns {
        claude: all(CLAUDE_PATTERNS),
        codex: all(CODEX_PATTERNS),
        generic: all(GENERIC_PATTERNS),
        model_scoped: Pattern::new(MODEL_SCOPED),
        epoch: Pattern::new(EPOCH),
        relative: Pattern::new(RELATIVE),
        clock: Pattern::new(CLOCK),
        duration: Pattern::new(DURATION),
    }
});

/// Sums every `<n><unit>` in `s`, in milliseconds.
fn parse_duration_ms(s: &str) -> f64 {
    let p = &PATTERNS.duration;
    let mut ms = 0.0;
    let mut from = 0;
    while let Some(c) = p.captures_from(s, from) {
        let n: f64 = group(s, &c, 1).and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let unit = group(s, &c, 2)
            .and_then(|u| u.bytes().next())
            .unwrap_or(b's');
        ms += n * match unit.to_ascii_lowercase() {
            b'd' => 86_400_000.0,
            b'h' => 3_600_000.0,
            b'm' => 60_000.0,
            _ => 1000.0,
        };
        from = c[0].map_or(s.len(), |(_, end)| end);
    }
    ms
}

/// Month number (1-12) from a name's first three letters.
fn month_number(name: &str) -> Option<i8> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let head = name.get(..3)?.to_ascii_lowercase();
    MONTHS.iter().position(|m| *m == head).map(|i| i as i8 + 1)
}

/// A time-only reset this recently past has just happened: the server lags the reset by a few
/// seconds, so a session started on the dot is still refused with the old time. Reading that as
/// tomorrow paused a board for 24 hours (Twilight pilot 10); retry shortly instead.
const JUST_PASSED: SignedDuration = SignedDuration::from_mins(30);
const JUST_PASSED_RETRY: SignedDuration = SignedDuration::from_mins(2);

struct Clock {
    hour: i16,
    minute: i16,
    month: Option<i8>,
    day: Option<i16>,
    year: Option<i16>,
}

/// The next instant at the given wall-clock time in `zone`. Without a date, a time already
/// past today means tomorrow, unless it only just passed; a dated time more than a day past
/// without a year means next year. Times in a DST gap move forward, repeated times take the
/// earlier instant (jiff's `compatible`, as JS `Date` does).
fn zoned_clock(now: Timestamp, t: Clock, zone: &TimeZone) -> Option<Timestamp> {
    let today = now.to_zoned_datetime(zone.clone()).date();
    let mut year = t.year.unwrap_or(today.year());
    let month = t.month.unwrap_or(today.month());
    let day = match t.day {
        Some(d) => i8::try_from(d).ok()?,
        None => today.day(),
    };
    let hour = i8::try_from(t.hour).ok()?;
    let minute = i8::try_from(t.minute).ok()?;
    let wall = |date: Date| {
        let dt = DateTime::new(date.year(), date.month(), date.day(), hour, minute, 0, 0).ok()?;
        zone.to_ambiguous_timestamp(dt).compatible().ok()
    };
    let date = Date::new(year, month, day).ok()?;
    let mut candidate = wall(date)?;
    if t.year.is_none() && t.month.is_some() && candidate < now - SignedDuration::from_hours(24) {
        year += 1;
        candidate = wall(Date::new(year, month, day).ok()?)?;
    } else if t.month.is_none() && candidate <= now {
        if now.duration_since(candidate) <= JUST_PASSED {
            return now.checked_add(JUST_PASSED_RETRY).ok();
        }
        candidate = wall(date.tomorrow().ok()?)?;
    }
    Some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// The "local" zone of the ported TS tests, which ran in the machine's zone.
    fn local() -> TimeZone {
        TimeZone::get("America/Chicago").unwrap()
    }

    fn local_at(s: &str) -> Timestamp {
        local()
            .to_ambiguous_timestamp(s.parse::<jiff::civil::DateTime>().unwrap())
            .compatible()
            .unwrap()
    }

    type DetectRow<'a> = (
        &'a str,
        Timestamp,
        &'a TimeZone,
        LimitSource,
        LimitScope,
        Option<Timestamp>,
    );

    /// planLimit.test.ts and runner.test.ts's `detectPlanLimit` cases, plus the TS outputs
    /// recorded for the extra rows (node on planLimit.ts, 2026-12-14).
    #[test]
    fn reset_parse_table() {
        let codex_now = local_at("2026-11-16T12:00");
        let at = ts("2026-11-18T07:41:02Z");
        let n5 = ts("2026-11-05T12:00:00Z");
        let n20 = ts("2026-12-20T12:00:00Z");
        let utc = TimeZone::UTC;
        #[rustfmt::skip]
        let detect_rows: &[DetectRow] = &[
            // codex plan-limit text (codex-cli 0.169, U+2019 apostrophe, local reset time)
            ("You’ve hit your usage limit. Try again at Nov 17th, 2026 9:05 AM.", codex_now, &local(),
             LimitSource::Codex, LimitScope::Provider, Some(local_at("2026-11-17T09:05"))),
            ("You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 3:15 PM.",
             codex_now, &local(), LimitSource::Codex, LimitScope::Provider, Some(local_at("2026-11-16T15:15"))),
            ("You’ve hit your usage limit for GPT-6.1-Sol. Switch to another model now, or try again at 3:15 PM.",
             codex_now, &local(), LimitSource::Codex, LimitScope::Model, Some(local_at("2026-11-16T15:15"))),
            ("Your workspace is out of credits. Ask an admin to add more.", codex_now, &local(),
             LimitSource::Codex, LimitScope::Provider, None),
            ("You hit your spend cap for this workspace.", codex_now, &local(),
             LimitSource::Codex, LimitScope::Provider, None),
            // claude windowed text
            ("You've hit your 5-hour limit · resets 4:10am (America/New_York)", at, &utc,
             LimitSource::Claude, LimitScope::Provider, Some(ts("2026-11-18T09:10:00Z"))),
            ("You've hit your 5-hour limit · resets 4:10am (America/New_York)", ts("2026-12-13T23:00:00Z"), &utc,
             LimitSource::Claude, LimitScope::Provider, Some(ts("2026-12-14T09:10:00Z"))),
            // A date without a year that the clock pattern cannot read ("Nov 20, 9am").
            ("You’ve hit your weekly limit · resets Nov 20, 9am", at, &utc,
             LimitSource::Claude, LimitScope::Provider, None),
            ("You’ve hit your Opus weekly limit · resets Nov 20, 9am", at, &utc,
             LimitSource::Claude, LimitScope::Provider, None),
            // runner.test.ts
            ("Claude AI usage limit reached|1793000000", n5, &utc,
             LimitSource::Claude, LimitScope::Provider, Some(Timestamp::from_second(1_793_000_000).unwrap())),
            ("5-hour limit reached ∙ resets in 2h 30m", n5, &utc,
             LimitSource::Claude, LimitScope::Provider, Some(ts("2026-11-05T14:30:00Z"))),
            ("You've hit your usage limit. Upgrade to Pro or try again in 1 day 2 hours", n5, &utc,
             LimitSource::Codex, LimitScope::Provider, Some(ts("2026-11-06T14:00:00Z"))),
            ("Claude usage limit reached.", n5, &utc, LimitSource::Claude, LimitScope::Provider, None),
            // recorded extra rows
            ("rate limit reached for gpt in ChatGPT Plus", n20, &utc,
             LimitSource::Codex, LimitScope::Provider, None),
            ("Daily limit reached", n20, &utc, LimitSource::Claude, LimitScope::Provider, None),
            ("Your limit will reset at 5pm", n20, &utc,
             LimitSource::Claude, LimitScope::Provider, Some(ts("2026-12-20T17:00:00Z"))),
            ("You are out of extra usage", n20, &utc, LimitSource::Claude, LimitScope::Provider, None),
            ("line one\r\nClaude AI usage limit reached|1793000000\nmore", n20, &utc,
             LimitSource::Claude, LimitScope::Provider, Some(Timestamp::from_second(1_793_000_000).unwrap())),
        ];
        for (text, now, tz, source, scope, reset) in detect_rows {
            let got = detect_at(text, *now, tz).unwrap_or_else(|| panic!("no limit in {text:?}"));
            assert_eq!(
                (got.source, got.scope, got.reset_at),
                (*source, *scope, *reset),
                "{text:?}"
            );
            assert!(!got.message.contains("|1793"), "{:?}", got.message);
        }

        #[rustfmt::skip]
        let reset_rows: &[(&str, Timestamp, Option<Timestamp>)] = &[
            // 12:00Z = 07:00 New York (EST): 3pm NY today = 20:00Z; 6am already passed -> tomorrow.
            ("resets 3pm (America/New_York)", n5, Some(ts("2026-11-05T20:00:00Z"))),
            ("resets 6am (America/New_York)", n5, Some(ts("2026-11-06T11:00:00Z"))),
            ("Weekly limit reached ∙ resets Nov 9 at 3:30pm (UTC)", n5, Some(ts("2026-11-09T15:30:00Z"))),
            // A dated reset more than a day past is next year.
            ("resets Jan 2 at 9am (UTC)", ts("2026-12-20T00:00:00Z"), Some(ts("2027-01-02T09:00:00Z"))),
            // An unknown zone falls back to the local one.
            ("resets 5pm (Bogus/Zone)", n20, Some(ts("2026-12-20T17:00:00Z"))),
            ("reset at 3:05 PM", n20, Some(ts("2026-12-20T15:05:00Z"))),
            ("try again in 90s", n20, Some(ts("2026-12-20T12:01:30Z"))),
            ("resets in 1.5h", n20, Some(ts("2026-12-20T13:30:00Z"))),
            // `2h` runs into `30m`, so only `30m` reads (as in TS).
            ("resets in 2h30m", n20, Some(ts("2026-12-20T12:30:00Z"))),
            ("x | 1793000000123 y", n20, Some(Timestamp::from_millisecond(1_793_000_000_123).unwrap())),
            ("x |17930000001234", n20, None),
            // DST: 2:30am on 2026-03-08 does not exist in New York; jiff moves it forward to
            // 3:30 EDT (TS's offset guess gave 06:30Z, i.e. 1:30 EST). The repeated 1:30am on
            // 2026-11-01 takes the earlier (EDT) instant, as TS did.
            ("resets Mar 8 at 2:30am (America/New_York)", ts("2026-03-01T00:00:00Z"), Some(ts("2026-03-08T07:30:00Z"))),
            ("resets Nov 1 at 1:30am (America/New_York)", ts("2026-10-20T00:00:00Z"), Some(ts("2026-11-01T05:30:00Z"))),
        ];
        for (text, now, want) in reset_rows {
            assert_eq!(parse_reset(text, *now, &utc), *want, "{text:?}");
        }

        for text in [
            "Error: ENOENT: no such file",
            "All tests passed",
            "added a login form to the settings page",
        ] {
            assert_eq!(detect_at(text, n5, &utc), None, "{text:?}");
        }
    }

    // Twilight pilot 10: the CLI still refused for a few seconds after the stated reset
    // ("resets 10:10am" at 10:10:03); reading that as tomorrow paused a board for 24 hours.
    #[test]
    fn just_passed_reset_retries_in_2m() {
        let at = ts("2026-12-13T15:10:03Z");
        let text = "You've hit your 5-hour limit · resets 10:10am (America/New_York)";
        let got = detect_at(text, at, &TimeZone::UTC).unwrap();
        assert_eq!(got.reset_at, Some(at + SignedDuration::from_mins(2)));
        // 30 minutes past is still "just passed"; 31 is tomorrow.
        let edge = ts("2026-12-13T15:40:00Z");
        assert_eq!(
            parse_reset("resets 10:10am (America/New_York)", edge, &TimeZone::UTC),
            Some(edge + SignedDuration::from_mins(2))
        );
        assert_eq!(
            parse_reset(
                "resets 10:10am (America/New_York)",
                ts("2026-12-13T15:41:00Z"),
                &TimeZone::UTC
            ),
            Some(ts("2026-12-14T15:10:00Z"))
        );
    }

    #[test]
    fn generic_429_without_reset_backs_off_5_minutes() {
        let now = ts("2026-11-05T12:00:00Z");
        let got = detect_at(
            r#"API Error: 429 {"type":"error","error":{"type":"rate_limit_error"}}"#,
            now,
            &TimeZone::UTC,
        )
        .unwrap();
        assert_eq!(got.source, LimitSource::Unknown);
        assert_eq!(got.reset_at, Some(now + GENERIC_RATE_LIMIT_BACKOFF));
        let got = detect_at(
            "HTTP 429 Too Many Requests: rate exceeded",
            now,
            &TimeZone::UTC,
        );
        assert_eq!(
            got.unwrap().reset_at,
            Some(now + SignedDuration::from_mins(5))
        );
    }

    #[test]
    fn expired_login_pauses_rather_than_fails() {
        let now = ts("2026-12-01T03:16:00Z");
        let got = detect_at(
            "Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again",
            now,
            &TimeZone::UTC,
        )
        .expect("a login expiry is a plan limit, so the board pauses");
        assert_eq!(
            (got.source, got.scope, got.reset_at),
            (LimitSource::Claude, LimitScope::Provider, None)
        );
        let got = detect_at("Invalid API key · Please run /login", now, &TimeZone::UTC);
        assert_eq!(got.unwrap().source, LimitSource::Claude);
    }

    #[test]
    fn message_drops_the_epoch_and_caps_at_300_chars() {
        let now = ts("2026-11-05T12:00:00Z");
        let got = detect_at(
            "  Claude AI usage limit reached|1793000000  ",
            now,
            &TimeZone::UTC,
        );
        assert_eq!(got.unwrap().message, "Claude AI usage limit reached");
        let long = format!("usage limit reached {}", "é".repeat(400));
        let got = detect_at(&long, now, &TimeZone::UTC).unwrap();
        assert_eq!(got.message.chars().count(), 300);
    }

    #[test]
    fn structured_rate_limit_events_only_when_rejected() {
        let got = detect_event(&serde_json::json!({
            "type": "rate_limit_event",
            "rate_limit_info": {"status": "rejected", "resetsAt": 1_793_000_000},
        }))
        .unwrap();
        assert_eq!(
            got.reset_at,
            Some(Timestamp::from_second(1_793_000_000).unwrap())
        );
        assert_eq!(got.source, LimitSource::Claude);
        assert_eq!(
            detect_event(&serde_json::json!({
                "type": "rate_limit_event",
                "rate_limit_info": {"status": "allowed_warning"},
            })),
            None
        );
        assert_eq!(
            detect_event(&serde_json::json!({"type": "assistant"})),
            None
        );
        let ms = detect_event(&serde_json::json!({
            "type": "rate_limit", "status": "exceeded", "resetAt": 1_793_000_000_123_i64,
        }))
        .unwrap();
        assert_eq!(
            ms.reset_at,
            Some(Timestamp::from_millisecond(1_793_000_000_123).unwrap())
        );
    }
    #[test]
    fn detection_reads_a_bounded_prefix_and_suffix() {
        let now = ts("2026-11-05T12:00:00Z");
        let filler = "ok line\n".repeat(50_000);
        let tail_limit = format!("{filler}Claude AI usage limit reached|1793000000");
        let got = detect_at(&tail_limit, now, &TimeZone::UTC).expect("a limit at the end is seen");
        assert_eq!(
            got.reset_at,
            Some(Timestamp::from_second(1_793_000_000).unwrap())
        );
        let head_limit = format!("usage limit reached\n{filler}");
        assert!(detect_at(&head_limit, now, &TimeZone::UTC).is_some());
        let middle = format!("{filler}usage limit reached\n{filler}");
        assert_eq!(
            detect_at(&middle, now, &TimeZone::UTC),
            None,
            "the middle is not read"
        );
        // Multi-byte text cut at the window edges stays valid.
        let wide = format!("{}usage limit reached", "é".repeat(DETECT_WINDOW));
        assert!(detect_at(&wide, now, &TimeZone::UTC).is_some());
    }

    #[test]
    fn plan_window_takes_the_fullest_window() {
        let real: Value = serde_json::from_str(
            r#"{"type": "rate_limit_event", "rate_limit_info": {"status": "allowed",
            "resetsAt": 1797502200, "rateLimitType": "five_hour", "unifiedWindows": {
            "five_hour": {"utilization": 0.02, "resetsAt": 1797502200, "status": "allowed"},
            "seven_day": {"utilization": 0.57, "resetsAt": 1797872400, "status": "allowed"}}}}"#,
        )
        .unwrap();
        assert_eq!(
            plan_window(&real),
            Some(PlanWindow {
                utilization: 0.57,
                resets_at: Some(Timestamp::from_second(1_797_872_400).unwrap()),
            })
        );
        let own = serde_json::json!({"type": "rate_limit_event",
            "rate_limit_info": {"status": "allowed_warning", "utilization": 96}});
        assert_eq!(
            plan_window(&own),
            Some(PlanWindow {
                utilization: 0.96,
                resets_at: None
            })
        );
        let none = serde_json::json!({"type": "rate_limit_event",
            "rate_limit_info": {"status": "allowed"}});
        assert_eq!(plan_window(&none), None);
        assert_eq!(
            plan_window(&serde_json::json!({"type": "assistant", "utilization": 1})),
            None
        );
    }

    #[test]
    fn turn_cap_follows_the_estimate_with_spare_turns() {
        // 30 minutes: 90 turns, plus 2 spare.
        assert_eq!(turn_cap(Some(30.0), None, 2), Some(92));
        // Short and huge estimates are clamped before the spare turns.
        assert_eq!(turn_cap(Some(0.1), None, 2), Some(MIN_TURNS + 2));
        assert_eq!(turn_cap(Some(1e9), None, 2), Some(MAX_TURNS + 2));
        // `--turn-cap` is a ceiling, and the cap of a task without an estimate.
        assert_eq!(turn_cap(Some(30.0), Some(50), 2), Some(50));
        assert_eq!(turn_cap(None, Some(50), 2), Some(50));
        assert_eq!(turn_cap(None, None, 2), None);
        assert_eq!(turn_cap(Some(f64::NAN), None, 2), None);
    }

    #[test]
    fn caps_and_wind_down() {
        use super::super::claude::Usage;
        let u = Usage {
            input: 100,
            output: 100,
            cache_read: 1000,
            cache_creation: 100,
        };
        assert_eq!(weighted_tokens(&u), 100 + 500 + 100 + 125);
        let caps = SessionCaps {
            tokens: 1000,
            tool_calls: 10,
        };
        let s = |secs: u64| Duration::from_secs(secs);
        let base = SessionUse {
            active: s(10),
            budget: s(100),
            wall: s(10),
            wall_cap: s(300),
            turns: 1,
            turn_cap: Some(40),
            tokens: 100,
            tool_calls: 1,
        };
        assert_eq!(over_cap(&base, &caps), None);
        assert_eq!(
            over_cap(
                &SessionUse {
                    tokens: 1001,
                    ..base
                },
                &caps
            )
            .map(|c| c.0),
            Some(TOKEN_CAP)
        );
        assert_eq!(
            over_cap(
                &SessionUse {
                    tool_calls: 11,
                    ..base
                },
                &caps
            )
            .map(|c| c.0),
            Some(TOOL_CAP)
        );
        assert_eq!(
            over_cap(
                &SessionUse {
                    tool_calls: 10,
                    ..base
                },
                &caps
            ),
            None
        );
        assert_eq!(wind_down(&base, &caps, Some(0.9)), None);
        let time = wind_down(
            &SessionUse {
                active: s(85),
                ..base
            },
            &caps,
            None,
        )
        .unwrap();
        assert!(time.contains("85% of its time"), "{time}");
        let wall = wind_down(
            &SessionUse {
                wall: s(270),
                ..base
            },
            &caps,
            None,
        )
        .unwrap();
        assert!(wall.contains("90% of its time"), "{wall}");
        let turns = wind_down(&SessionUse { turns: 34, ..base }, &caps, None).unwrap();
        assert!(turns.contains("of its turns"), "{turns}");
        let tokens = wind_down(
            &SessionUse {
                tokens: 850,
                ..base
            },
            &caps,
            None,
        )
        .unwrap();
        assert!(tokens.contains("of its tokens"), "{tokens}");
        let window = wind_down(&base, &caps, Some(0.95)).unwrap();
        assert!(window.contains("95% used"), "{window}");
        assert!(wind_down_message(&window).contains(".thrust/worker/handoff.md"));
    }

    #[test]
    fn test_tallies_parse_and_compare() {
        let cargo = "test result: ok. 23 passed; 1 failed; 0 ignored\n\
                     test result: ok. 2 passed; 0 failed; 0 ignored";
        assert_eq!(
            test_tally(cargo),
            Some(Tally {
                passed: 25,
                failed: 1
            })
        );
        assert_eq!(
            test_tally("==== 3 failed, 20 passed in 1.20s ===="),
            Some(Tally {
                passed: 20,
                failed: 3
            })
        );
        assert_eq!(test_tally("ok"), None);
        assert_eq!(test_tally("the test passed"), None);
        let first = Tally {
            passed: 20,
            failed: 3,
        };
        assert!(
            Tally {
                passed: 21,
                failed: 3
            }
            .beats(&first)
        );
        assert!(
            Tally {
                passed: 20,
                failed: 2
            }
            .beats(&first)
        );
        assert!(!first.beats(&first));
    }
}
