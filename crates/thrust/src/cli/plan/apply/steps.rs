//! Runs the plan steps of `plan apply` as commands of their own.

use super::*;

pub(super) fn command_line(argv: &[String]) -> String {
    let words: Vec<String> = argv.iter().map(|a| quote(a)).collect();
    format!("thrust {}", words.join(" "))
}

/// Runs one command through the command table, as typed, with `--json`.
pub(super) fn run_step(cwd: &Path, argv: &[String]) -> Result<Value, CliError> {
    let mut full = argv.to_vec();
    full.push("--json".to_owned());
    let (text, code) = Cx::new(cwd.to_path_buf()).dispatch(&full)?;
    if code != 0 {
        return Err(board_err(
            Code::Invalid,
            format!("exit {code}: {}", output::clean(&text, 600)),
        ));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The error of the step that failed, naming it and the steps that already ran.
pub(super) fn stopped(err: CliError, argv: &[String], ran: &[&str]) -> CliError {
    let done = if ran.is_empty() {
        "nothing ran before it".to_owned()
    } else {
        format!("already ran: {}", ran.join("; "))
    };
    let at = command_line(argv);
    match err {
        CliError::Usage(m) => board_err(
            Code::Invalid,
            format!("plan apply stopped at `{at}`: {m}; {done}"),
        ),
        CliError::Board(mut b) => {
            b.message = format!("plan apply stopped at `{at}`: {}; {done}", b.message);
            CliError::Board(b)
        }
    }
}
