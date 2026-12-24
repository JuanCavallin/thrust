//! Stands in for `claude` and keeps every session of a study run under one spending cap.
//!
//! Each session reserves its allowance in a shared ledger before it starts, runs with
//! `--max-budget-usd` set to that allowance, and settles with the cost its result reports. A
//! session that dies without a result stays charged for its whole allowance. Claude checks its
//! budget between turns, so a session can pass its allowance by one turn; the real cost is
//! what gets recorded. Each session's output is also kept as `<id>.jsonl` beside the ledger.
//!
//! Build with `rustc -O -o capped_claude.exe capped_claude.rs`, then point `THRUST_CLAUDE_BIN` at it.
//! `THRUST_CAP_BIN` is the real Claude, `THRUST_CAP_LEDGER` a file outside the repository,
//! `THRUST_CAP_USD` the cap for the run, `THRUST_CAP_SESSION_USD` the most one session may take,
//! Without `THRUST_CAP_USD` nothing is capped and the ledger only records what was spent.
//! `THRUST_CAP_MODEL` the model every session uses, whatever it was asked to use.

use std::env;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::process::{exit, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn refuse(why: &str) -> ! {
    eprintln!("capped_claude: {why}");
    exit(75)
}

fn var(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| refuse(&format!("{name} is not set")))
}

fn dollars(name: &str) -> f64 {
    match var(name).parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => v,
        _ => refuse(&format!("{name} is not a positive amount")),
    }
}

/// The value of `key` at the top level of a one-line JSON object, as written.
fn top<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (mut depth, mut start, mut quoted, mut escaped) = (0, 0, false, false);
    for (i, c) in line.char_indices() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '{' | '[' => {
                depth += 1;
                if depth == 1 {
                    start = i + 1;
                }
            }
            ',' | '}' | ']' => {
                if depth == 1 {
                    if let Some((k, v)) = line[start..i].split_once(':') {
                        if k.trim().trim_matches('"') == key {
                            return Some(v.trim());
                        }
                    }
                    start = i + 1;
                }
                if c != ',' {
                    depth -= 1;
                }
            }
            _ => {}
        }
    }
    None
}

/// Dollars spent or still reserved: a session's `spent` line replaces its `reserve` line.
fn charged(ledger: &str) -> f64 {
    let mut rows: Vec<(&str, f64)> = Vec::new();
    for line in ledger.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let [id, _, amount] = f[..] else {
            refuse("the ledger has a line it cannot read")
        };
        let Ok(amount) = amount.parse() else {
            refuse("the ledger has an amount it cannot read")
        };
        match rows.iter_mut().find(|r| r.0 == id) {
            Some(r) => r.1 = amount,
            None => rows.push((id, amount)),
        }
    }
    rows.iter().map(|r| r.1).sum()
}

fn open_ledger(path: &str) -> File {
    let f = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)
        .unwrap_or_else(|e| refuse(&format!("cannot open the ledger: {e}")));
    if let Err(e) = f.lock() {
        refuse(&format!("cannot lock the ledger: {e}"));
    }
    f
}

fn main() {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    let mut child = Command::new(var("THRUST_CAP_BIN"));
    // `--version` and `--help` start no session and cost nothing.
    if args.iter().any(|a| a == "--version" || a == "--help") {
        child.args(&args);
        let code = child.status().ok().and_then(|s| s.code());
        exit(code.unwrap_or(1));
    }
    if !args.iter().any(|a| a == "-p" || a == "--print") {
        refuse("only print-mode sessions can be capped");
    }
    // With routing the board's choice for a task stands; else every session gets the run's model.
    let mut model = OsString::from(var("THRUST_CAP_MODEL"));
    if let Some(i) = args.iter().position(|a| a == "--model") {
        let asked = args.drain(i..(i + 2).min(args.len())).nth(1);
        if env::var_os("THRUST_CAP_ROUTE").is_some() {
            model = asked.unwrap_or(model);
        }
    }
    // First, so that a list flag at the end cannot swallow it.
    child.arg("--model").arg(model).args(&args);

    let caps = env::var_os("THRUST_CAP_USD")
        .map(|_| (dollars("THRUST_CAP_USD"), dollars("THRUST_CAP_SESSION_USD")));
    let path = var("THRUST_CAP_LEDGER");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let id = format!("{}-{}", now.as_millis(), std::process::id());

    let mut ledger = open_ledger(&path);
    let mut text = String::new();
    if ledger.seek(SeekFrom::Start(0)).is_err() || ledger.read_to_string(&mut text).is_err() {
        refuse("cannot read the ledger");
    }
    let mut allowance = 0.0;
    if let Some((cap, per_session)) = caps {
        allowance = per_session.min(cap - charged(&text));
        // Too little to finish anything: starting would only waste what is left.
        if allowance < per_session / 4.0 {
            refuse("the run's spending cap is reached; no session was started");
        }
        child.args(["--max-budget-usd", &format!("{allowance:.6}")]);
    }
    if writeln!(ledger, "{id}\treserve\t{allowance:.6}").is_err() {
        refuse("cannot write the ledger");
    }
    drop(ledger);

    let mut child = child.stdout(Stdio::piped()).spawn().unwrap_or_else(|e| {
        let _ = writeln!(open_ledger(&path), "{id}\tspent\t0");
        refuse(&format!("cannot start Claude: {e}"))
    });
    let kept = std::path::Path::new(&path).with_file_name(format!("{id}.jsonl"));
    let mut kept = File::create(kept).ok();
    let mut out = std::io::stdout();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let (mut line, mut cost) = (Vec::new(), None::<f64>);
    while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        let _ = out.write_all(&line).and_then(|()| out.flush());
        if let Some(f) = &mut kept {
            let _ = f.write_all(&line);
        }
        let text = String::from_utf8_lossy(&line);
        if top(&text, "type") == Some("\"result\"") {
            let c = top(&text, "total_cost_usd").and_then(|v| v.parse::<f64>().ok());
            cost = match (cost, c) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
        }
        line.clear();
    }
    let status = child.wait();
    if let Some(c) = cost {
        let _ = writeln!(open_ledger(&path), "{id}\tspent\t{c:.6}");
    }
    exit(status.ok().and_then(|s| s.code()).unwrap_or(1))
}
