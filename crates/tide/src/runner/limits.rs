//! Plan-limit detection for the `claude` CLI, ported from the TS `planLimit.ts`.
//!
//! The CLI reports "you are out of plan" as text, in formats that change between versions. This
//! recognises the formats seen so far and extracts the reset time when one is given. Anything
//! unrecognised is `None`; the runner keeps the session's raw tail so new formats can be added.
//! A detection without a reset time is still a plan limit: the runner pauses for a default
//! backoff and probes again. An expired login is detected the same way, so the board pauses
//! until someone signs in again instead of failing tasks.

use std::sync::LazyLock;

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
    let raw = present(&info, "resetsAt")
        .or_else(|| present(&info, "resets_at"))
        .or_else(|| present(&info, "resetAt"))
        .and_then(|v| v.as_f64());
    let reset_at = raw.and_then(|n| {
        let ms = if n < 1e12 { n * 1000.0 } else { n };
        Timestamp::from_millisecond(ms as i64).ok()
    });
    Some(PlanLimit {
        reset_at,
        scope: LimitScope::Provider,
        source: LimitSource::Claude,
        message: format!("{ty}: {status}"),
    })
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
}
