//! Conditions that clear a blocked task on their own (spec: runner resilience, section 4).
//!
//! A condition is a comma-joined list of at most [`MAX_CONDITIONS`] items, each at most
//! [`MAX_ITEM_LEN`] chars, all of which must hold:
//!
//! - `needs:<program>`: the program resolves on the PATH (a plain name, no separators).
//! - `mem:<size>`: available memory is at least `size` (`512M`, `4G`, `1048576`; binary units).
//! - `file:<relative path>`: the path exists under the repo root (no absolute paths, no `..`).
//! - `after:<RFC 3339 time | duration>`: now is at or past that time. A duration (`30m`,
//!   `1h30m`, `2d`) is resolved against the `now` given to [`Unblock::parse`].
//! - `decision:<id>`: the decision has been answered (spec: planner, section 5).
//! - `board:<id>`: the board is done or cancelled (a child board, spec: planner, section 6).
//!
//! Parsing produces a normalized form ([`Unblock`]'s `Display`) that parses back to itself, so the
//! store keeps the normalized string. Nothing here runs a command or touches the file system:
//! evaluation goes through a [`Probe`].

use std::fmt;

/// Most conditions in one `--until`.
pub const MAX_CONDITIONS: usize = 8;
/// Longest single condition, in chars.
pub const MAX_ITEM_LEN: usize = 200;

/// What the world looks like right now, as far as conditions care.
pub trait Probe {
    /// Whether `program` (a plain name) resolves to an executable.
    fn resolves(&self, program: &str) -> bool;
    /// Available physical memory in bytes, `None` when unknown.
    fn available_memory(&self) -> Option<u64>;
    /// Whether `rel` (a normalized relative path with `/` separators) exists under the root.
    fn file_exists(&self, rel: &str) -> bool;
    /// Seconds since the Unix epoch.
    fn now(&self) -> i64;
    /// Whether decision `id` has been answered.
    fn decision_answered(&self, id: &str) -> bool;
    /// Whether board `id` is settled: done or cancelled.
    fn board_settled(&self, id: &str) -> bool;
}

/// One condition, normalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cond {
    Needs(String),
    Mem(u64),
    File(String),
    /// Unix seconds.
    After(i64),
    /// A decision id.
    Decision(String),
    /// A board id.
    Board(String),
}

impl Cond {
    /// Whether this condition holds now. Unknown memory never satisfies `mem:`.
    pub fn holds(&self, probe: &dyn Probe) -> bool {
        match self {
            Cond::Needs(p) => probe.resolves(p),
            Cond::Mem(n) => probe.available_memory().is_some_and(|a| a >= *n),
            Cond::File(f) => probe.file_exists(f),
            Cond::After(t) => probe.now() >= *t,
            Cond::Decision(id) => probe.decision_answered(id),
            Cond::Board(id) => probe.board_settled(id),
        }
    }
}

impl fmt::Display for Cond {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cond::Needs(p) => write!(f, "needs:{p}"),
            Cond::Mem(n) => write!(f, "mem:{}", format_size(*n)),
            Cond::File(p) => write!(f, "file:{p}"),
            Cond::After(t) => write!(f, "after:{}", format_rfc3339(*t)),
            Cond::Decision(id) => write!(f, "decision:{id}"),
            Cond::Board(id) => write!(f, "board:{id}"),
        }
    }
}

/// A parsed, normalized condition list; all items must hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unblock(Vec<Cond>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnblockError {
    #[error("empty unblock condition")]
    Empty,
    #[error("empty item in unblock condition (stray comma?)")]
    EmptyItem,
    #[error("too many unblock conditions: {0} (at most {MAX_CONDITIONS})")]
    TooMany(usize),
    #[error("unblock condition too long: {0} chars (at most {MAX_ITEM_LEN})")]
    TooLong(usize),
    #[error(
        "unknown unblock condition `{0}` (expected needs:, mem:, file:, after:, decision: or board:)"
    )]
    UnknownKind(String),
    #[error("needs: wants a plain program name (letters, digits, `.`, `_`, `+`, `-`), got `{0}`")]
    BadProgram(String),
    #[error("mem: wants a size like 512M or 4G, got `{0}`")]
    BadSize(String),
    #[error("file: wants a path relative to the repo root, got an absolute path `{0}`")]
    AbsolutePath(String),
    #[error("file: path may not contain `..`: `{0}`")]
    ParentDir(String),
    #[error("file: path is empty or invalid: `{0}`")]
    BadPath(String),
    #[error("after: wants an RFC 3339 time or a duration like 30m, got `{0}`")]
    BadTime(String),
    #[error("{0}: wants an id (letters, digits, `_`, `-`), got `{1}`")]
    BadId(&'static str, String),
}

impl Unblock {
    /// Parse and normalize `input`; `now` (Unix seconds) resolves `after:<duration>`.
    pub fn parse(input: &str, now: i64) -> Result<Self, UnblockError> {
        if input.trim().is_empty() {
            return Err(UnblockError::Empty);
        }
        let items: Vec<&str> = input.split(',').collect();
        if items.len() > MAX_CONDITIONS {
            return Err(UnblockError::TooMany(items.len()));
        }
        items
            .into_iter()
            .map(|item| parse_item(item.trim(), now))
            .collect::<Result<Vec<_>, _>>()
            .map(Unblock)
    }

    pub fn conds(&self) -> &[Cond] {
        &self.0
    }

    /// Whether every condition holds.
    pub fn holds(&self, probe: &dyn Probe) -> bool {
        self.0.iter().all(|c| c.holds(probe))
    }
}

impl fmt::Display for Unblock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, c) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

fn parse_item(item: &str, now: i64) -> Result<Cond, UnblockError> {
    if item.is_empty() {
        return Err(UnblockError::EmptyItem);
    }
    let len = item.chars().count();
    if len > MAX_ITEM_LEN {
        return Err(UnblockError::TooLong(len));
    }
    let Some((kind, value)) = item.split_once(':') else {
        return Err(UnblockError::UnknownKind(item.to_string()));
    };
    let value = value.trim();
    match kind.trim() {
        "needs" => parse_program(value).map(Cond::Needs),
        "mem" => parse_size(value)
            .map(Cond::Mem)
            .ok_or_else(|| UnblockError::BadSize(value.to_string())),
        "file" => parse_rel_path(value).map(Cond::File),
        "after" => parse_after(value, now)
            .map(Cond::After)
            .ok_or_else(|| UnblockError::BadTime(value.to_string())),
        "decision" => parse_id("decision", value).map(Cond::Decision),
        "board" => parse_id("board", value).map(Cond::Board),
        other => Err(UnblockError::UnknownKind(other.to_string())),
    }
}

fn parse_program(v: &str) -> Result<String, UnblockError> {
    let ok = !v.is_empty()
        && v != "."
        && v != ".."
        && !v.starts_with('-')
        && v.chars().all(is_program_char);
    if ok {
        Ok(v.to_string())
    } else {
        Err(UnblockError::BadProgram(v.to_string()))
    }
}

/// A board, task or decision id: `b_<uuid>`, `d_<uuid>` and the like.
fn parse_id(kind: &'static str, v: &str) -> Result<String, UnblockError> {
    let ok = !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(v.to_string())
    } else {
        Err(UnblockError::BadId(kind, v.to_string()))
    }
}

fn is_program_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')
}

const UNITS: [(char, u32); 4] = [('T', 40), ('G', 30), ('M', 20), ('K', 10)];

/// `1048576`, `512M`, `4G`, `4GB`, `4GiB`, case-insensitive; binary units.
fn parse_size(v: &str) -> Option<u64> {
    let upper = v.to_ascii_uppercase();
    let s = upper
        .strip_suffix("IB")
        .or_else(|| upper.strip_suffix('B'))
        .unwrap_or(&upper);
    let digits_end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (digits, unit) = s.split_at(digits_end);
    // `iB` needs a unit before it: `4IB` is not a size.
    if digits.is_empty() || (unit.is_empty() && upper.ends_with("IB")) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    let shift = match unit {
        "" => 0,
        u => {
            let mut chars = u.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            UNITS.iter().find(|(k, _)| *k == c)?.1
        }
    };
    n.checked_mul(1u64 << shift)
}

fn format_size(n: u64) -> String {
    if n > 0 {
        for (c, shift) in UNITS {
            if n.is_multiple_of(1u64 << shift) {
                return format!("{}{c}", n >> shift);
            }
        }
    }
    n.to_string()
}

fn parse_rel_path(v: &str) -> Result<String, UnblockError> {
    let bad = || UnblockError::BadPath(v.to_string());
    if v.is_empty() || v.chars().any(|c| c.is_control()) {
        return Err(bad());
    }
    let unified = v.replace('\\', "/");
    let bytes = unified.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if unified.starts_with('/') || drive {
        return Err(UnblockError::AbsolutePath(v.to_string()));
    }
    // A colon elsewhere is a Windows alternate data stream or device path: refuse.
    if unified.contains(':') {
        return Err(bad());
    }
    let mut parts = Vec::new();
    for seg in unified.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(UnblockError::ParentDir(v.to_string())),
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(bad());
    }
    Ok(parts.join("/"))
}

fn parse_after(v: &str, now: i64) -> Option<i64> {
    let t = if v.starts_with(|c: char| c.is_ascii_digit()) && !v.contains('-') {
        now.checked_add(parse_duration(v)?)?
    } else {
        parse_rfc3339(v)?
    };
    (0..=MAX_UNIX).contains(&t).then_some(t)
}

/// `30m`, `90s`, `1h30m`, `2d`: one or more number+unit pairs.
fn parse_duration(v: &str) -> Option<i64> {
    let mut total: i64 = 0;
    let mut rest = v;
    while !rest.is_empty() {
        let end = rest.find(|c: char| !c.is_ascii_digit())?;
        if end == 0 {
            return None;
        }
        let n: i64 = rest[..end].parse().ok()?;
        let mut chars = rest[end..].chars();
        let mult = match chars.next()? {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(mult)?)?;
        rest = chars.as_str();
    }
    Some(total)
}

/// 9999-12-31T23:59:59Z.
const MAX_UNIX: i64 = 253_402_300_799;

/// `YYYY-MM-DDTHH:MM:SS[.frac](Z|+HH:MM|-HH:MM)`; fractions round up to the next second.
fn parse_rfc3339(v: &str) -> Option<i64> {
    let b = v.as_bytes();
    if b.len() < 20 || !b.is_ascii() {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = &v[r];
        if s.bytes().all(|c| c.is_ascii_digit()) {
            s.parse().ok()
        } else {
            None
        }
    };
    if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
        return None;
    }
    if h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let mut i = 19;
    let mut frac = false;
    if b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            frac |= b[i] != b'0';
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let offset = match &v[i..] {
        "Z" | "z" => 0,
        tz if tz.len() == 6 && matches!(&tz[..1], "+" | "-") && &tz[3..4] == ":" => {
            let (oh, om) = (num(i + 1..i + 3)?, num(i + 4..i + 6)?);
            if oh > 23 || om > 59 {
                return None;
            }
            let o = oh * 3600 + om * 60;
            if tz.starts_with('-') { -o } else { o }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s - offset;
    Some(secs + i64::from(frac))
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn format_rfc3339(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-15T12:00:00Z.
    const NOW: i64 = 1_797_336_000;

    struct Fake {
        programs: &'static [&'static str],
        mem: Option<u64>,
        files: &'static [&'static str],
        now: i64,
        answered: &'static [&'static str],
        settled: &'static [&'static str],
    }

    impl Probe for Fake {
        fn resolves(&self, p: &str) -> bool {
            self.programs.contains(&p)
        }
        fn available_memory(&self) -> Option<u64> {
            self.mem
        }
        fn file_exists(&self, rel: &str) -> bool {
            self.files.contains(&rel)
        }
        fn now(&self) -> i64 {
            self.now
        }
        fn decision_answered(&self, id: &str) -> bool {
            self.answered.contains(&id)
        }
        fn board_settled(&self, id: &str) -> bool {
            self.settled.contains(&id)
        }
    }

    const FAKE: Fake = Fake {
        programs: &["uv", "node"],
        mem: Some(4 << 30),
        files: &["Cargo.lock", "target/release/thrust"],
        now: NOW,
        answered: &["d_1"],
        settled: &["b_child-1"],
    };

    /// Splits a `left => right` table row.
    fn row(r: &str) -> (&str, &str) {
        r.split_once(" => ").expect("table row has ` => `")
    }

    /// The variant name of an error, for table comparison.
    fn variant(e: &UnblockError) -> String {
        let dbg = format!("{e:?}");
        dbg.split('(').next().unwrap_or_default().to_string()
    }

    #[test]
    fn now_constant_matches_its_comment() {
        assert_eq!(format_rfc3339(NOW), "2026-12-15T12:00:00Z");
    }

    #[test]
    fn parses_and_normalizes() {
        let rows = [
            "needs:uv => needs:uv",
            "needs:python3.12 => needs:python3.12",
            " needs : g++  => needs:g++",
            "mem:4G => mem:4G",
            "mem:4096m => mem:4G",
            "mem:4GiB => mem:4G",
            "mem:512MB => mem:512M",
            "mem:1536M => mem:1536M",
            "mem:1048576 => mem:1M",
            "mem:1000 => mem:1000",
            "mem:0 => mem:0",
            "mem:2t => mem:2T",
            "file:Cargo.lock => file:Cargo.lock",
            "file:./target//release/thrust => file:target/release/thrust",
            "file:target\\release\\thrust => file:target/release/thrust",
            "after:30m => after:2026-12-15T12:30:00Z",
            "after:1h30m => after:2026-12-15T13:30:00Z",
            "after:90s => after:2026-12-15T12:01:30Z",
            "after:2d => after:2026-12-17T12:00:00Z",
            "after:0s => after:2026-12-15T12:00:00Z",
            "after:2027-01-01T00:00:00Z => after:2027-01-01T00:00:00Z",
            "after:2027-01-01t00:00:00z => after:2027-01-01T00:00:00Z",
            "after:2027-01-01 02:00:00+02:00 => after:2027-01-01T00:00:00Z",
            "after:2026-12-31T19:00:00-05:00 => after:2027-01-01T00:00:00Z",
            "after:2027-01-01T00:00:00.000Z => after:2027-01-01T00:00:00Z",
            "after:2027-01-01T00:00:00.25Z => after:2027-01-01T00:00:01Z",
            "after:2028-02-29T00:00:00Z => after:2028-02-29T00:00:00Z",
            "needs:uv,mem:2G => needs:uv,mem:2G",
            "needs:uv, file:a/b ,after:1m => needs:uv,file:a/b,after:2026-12-15T12:01:00Z",
            "decision:d_1 => decision:d_1",
            " decision : d_0a-9F  => decision:d_0a-9F",
            "board:b_26303254-2264-4fac-a9bb-3f52b5675ffa => board:b_26303254-2264-4fac-a9bb-3f52b5675ffa",
            "board:b_1,decision:d_2 => board:b_1,decision:d_2",
        ];
        for r in rows {
            let (input, want) = row(r);
            let got = Unblock::parse(input, NOW).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(got.to_string(), want, "input {input:?}");
            // The normalized form is a fixed point, whatever `now` is later.
            let again = Unblock::parse(want, NOW + 999_999).unwrap();
            assert_eq!(again, got, "reparse of {want}");
        }
    }

    #[test]
    fn refuses_bad_input() {
        let rows = [
            " => Empty",
            "    => Empty",
            "needs:uv, => EmptyItem",
            "needs:uv,,mem:1G => EmptyItem",
            "run:rm -rf / => UnknownKind",
            "NEEDS:uv => UnknownKind",
            "uv => UnknownKind",
            "needs:a/b => BadProgram",
            "needs:a\\b => BadProgram",
            "needs:C:uv => BadProgram",
            "needs:.. => BadProgram",
            "needs: => BadProgram",
            "needs:-rf => BadProgram",
            "needs:uv;rm => BadProgram",
            "needs:u v => BadProgram",
            "mem: => BadSize",
            "mem:G => BadSize",
            "mem:4X => BadSize",
            "mem:4GG => BadSize",
            "mem:4iB => BadSize",
            "mem:-1G => BadSize",
            "mem:1.5G => BadSize",
            "mem:99999999999T => BadSize",
            "file:/etc/x => AbsolutePath",
            "file:\\\\server\\share => AbsolutePath",
            "file:C:\\x => AbsolutePath",
            "file:c:x => AbsolutePath",
            "file:../x => ParentDir",
            "file:a/../../x => ParentDir",
            "file:a\\..\\x => ParentDir",
            "file: => BadPath",
            "file:./ => BadPath",
            "file:ab:stream => BadPath",
            "file:a\u{1}b => BadPath",
            "after: => BadTime",
            "after:soon => BadTime",
            "after:30 => BadTime",
            "after:30x => BadTime",
            "after:m => BadTime",
            "after:99999999999999d => BadTime",
            "after:2027-01-01 => BadTime",
            "after:2027-01-01T00:00:00 => BadTime",
            "after:2027-02-29T00:00:00Z => BadTime",
            "after:2027-13-01T00:00:00Z => BadTime",
            "after:2027-01-01T24:00:00Z => BadTime",
            "after:2027-01-01T00:00:00.Z => BadTime",
            "after:2027-01-01T00:00:00+2:00 => BadTime",
            "after:2027-01-01T00:00:00+24:00 => BadTime",
            "after:1969-12-31T23:59:59Z => BadTime",
            "decision: => BadId",
            "decision:d/1 => BadId",
            "decision:d 1 => BadId",
            "board:b:1 => BadId",
            "board:../b => BadId",
            "DECISION:d_1 => UnknownKind",
        ];
        for r in rows {
            let (input, want) = row(r);
            let got = Unblock::parse(input, NOW);
            let err = got.expect_err(input);
            assert_eq!(variant(&err), want, "input {input:?}: {err}");
        }
    }

    #[test]
    fn refusals_carry_the_offending_value() {
        use UnblockError::*;
        let err = |s: &str| Unblock::parse(s, NOW).unwrap_err();
        assert_eq!(err("needs:a/b"), BadProgram("a/b".into()));
        assert_eq!(err("file:/etc/x"), AbsolutePath("/etc/x".into()));
        assert_eq!(err("file:../x"), ParentDir("../x".into()));
        assert_eq!(err("mem:4X"), BadSize("4X".into()));
        assert_eq!(err("after:soon"), BadTime("soon".into()));
        assert_eq!(err("run:x"), UnknownKind("run".into()));
        assert_eq!(err("decision:a/b"), BadId("decision", "a/b".into()));
        assert_eq!(err("board:"), BadId("board", String::new()));
    }

    #[test]
    fn errors_read_clearly() {
        let e = Unblock::parse("file:../x", NOW).unwrap_err();
        assert_eq!(e.to_string(), "file: path may not contain `..`: `../x`");
        let e = Unblock::parse("needs:a/b", NOW).unwrap_err();
        assert!(e.to_string().contains("plain program name"), "{e}");
        let e = Unblock::parse("board:a b", NOW).unwrap_err();
        assert_eq!(
            e.to_string(),
            "board: wants an id (letters, digits, `_`, `-`), got `a b`"
        );
        let e = Unblock::parse("run:x", NOW).unwrap_err();
        assert!(e.to_string().contains("decision: or board:"), "{e}");
    }

    #[test]
    fn oversize_input_is_refused() {
        let nine = ["needs:uv"; MAX_CONDITIONS + 1].join(",");
        let got = Unblock::parse(&nine, NOW);
        assert_eq!(got, Err(UnblockError::TooMany(MAX_CONDITIONS + 1)));

        let eight = ["needs:uv"; MAX_CONDITIONS].join(",");
        let parsed = Unblock::parse(&eight, NOW).unwrap();
        assert_eq!(parsed.conds().len(), MAX_CONDITIONS);

        let long = format!("needs:{}", "a".repeat(MAX_ITEM_LEN));
        let got = Unblock::parse(&long, NOW);
        assert_eq!(got, Err(UnblockError::TooLong(MAX_ITEM_LEN + 6)));

        // The limit counts chars, not bytes.
        let at_limit = format!("file:{}", "é".repeat(MAX_ITEM_LEN - 5));
        assert!(Unblock::parse(&at_limit, NOW).is_ok());
    }

    #[test]
    fn evaluates_against_probe() {
        let rows = [
            "needs:uv => true",
            "needs:cargo => false",
            "mem:4G => true",
            "mem:4097M => false",
            "mem:1K => true",
            "file:Cargo.lock => true",
            "file:./target/release/thrust => true",
            "file:missing => false",
            "after:0s => true",
            "after:1s => false",
            "after:2026-12-15T11:59:59Z => true",
            "after:2026-12-15T12:00:01Z => false",
            "needs:uv,mem:1G,file:Cargo.lock,after:0m => true",
            "needs:uv,needs:cargo => false",
            "decision:d_1 => true",
            "decision:d_2 => false",
            "board:b_child-1 => true",
            "board:b_other => false",
            "decision:d_1,board:b_child-1,needs:uv => true",
            "decision:d_1,board:b_other => false",
        ];
        for r in rows {
            let (input, want) = row(r);
            let u = Unblock::parse(input, NOW).unwrap();
            assert_eq!(u.holds(&FAKE).to_string(), want, "input {input:?}");
        }
    }

    #[test]
    fn unknown_memory_never_satisfies() {
        let probe = Fake { mem: None, ..FAKE };
        assert!(!Unblock::parse("mem:0", NOW).unwrap().holds(&probe));
    }

    #[test]
    fn duration_is_fixed_at_parse_time() {
        let u = Unblock::parse("after:30m", NOW).unwrap();
        let later = |now| Fake { now, ..FAKE };
        assert!(!u.holds(&later(NOW + 1799)));
        assert!(u.holds(&later(NOW + 1800)));
    }

    #[test]
    fn civil_round_trip() {
        for t in [0, 951_782_400, 4_107_542_400, MAX_UNIX, NOW] {
            let s = format_rfc3339(t);
            assert_eq!(parse_rfc3339(&s), Some(t), "{s}");
        }
    }
}
