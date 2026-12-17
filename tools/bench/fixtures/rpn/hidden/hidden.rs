//! Hidden acceptance tests for the rpn benchmark: copied in after a run, never shown to it.

use std::io::Write;
use std::process::{Command, Stdio};

use rpn::eval::eval;
use rpn::format::format_number;
use rpn::lexer::{lex, Token};

fn calc(s: &str) -> Result<f64, String> {
    eval(&lex(s)?)
}

#[test]
fn lex_numbers_and_operators() {
    assert_eq!(
        lex("3 4.5 + -2 * 1e3 ^ /").unwrap(),
        vec![
            Token::Num(3.0),
            Token::Num(4.5),
            Token::Op('+'),
            Token::Num(-2.0),
            Token::Op('*'),
            Token::Num(1000.0),
            Token::Op('^'),
            Token::Op('/'),
        ]
    );
}

#[test]
fn lex_whitespace_and_empty() {
    assert_eq!(lex("").unwrap(), vec![]);
    assert_eq!(lex("  \t \n").unwrap(), vec![]);
    assert_eq!(lex("\t1\n 2  ").unwrap(), vec![Token::Num(1.0), Token::Num(2.0)]);
}

#[test]
fn lex_errors_name_the_first_bad_word() {
    assert_eq!(lex("1 x 2 y"), Err("bad token: x".to_string()));
    assert_eq!(lex("1 ++"), Err("bad token: ++".to_string()));
    assert_eq!(lex("inf"), Err("bad token: inf".to_string()));
    assert_eq!(lex("NaN"), Err("bad token: NaN".to_string()));
    assert_eq!(lex("1e999"), Err("bad token: 1e999".to_string()));
}

#[test]
fn eval_basic_operators() {
    assert_eq!(calc("3 4 +"), Ok(7.0));
    assert_eq!(calc("10 4 -"), Ok(6.0));
    assert_eq!(calc("3 4 *"), Ok(12.0));
    assert_eq!(calc("1 4 /"), Ok(0.25));
    assert_eq!(calc("2 10 ^"), Ok(1024.0));
    assert_eq!(calc("5 1 2 + 4 * + 3 -"), Ok(14.0));
    assert_eq!(calc("42"), Ok(42.0));
}

#[test]
fn eval_errors() {
    assert_eq!(calc("+"), Err("stack underflow".to_string()));
    assert_eq!(calc("1 +"), Err("stack underflow".to_string()));
    assert_eq!(calc("1 0 /"), Err("division by zero".to_string()));
    assert_eq!(calc("1 -0 /"), Err("division by zero".to_string()));
    assert_eq!(calc("10 400 ^"), Err("not finite".to_string()));
    assert_eq!(calc("1 2"), Err("expected 1 value, found 2".to_string()));
    assert_eq!(calc(""), Err("expected 1 value, found 0".to_string()));
}

#[test]
fn format_integers() {
    assert_eq!(format_number(3.0), "3");
    assert_eq!(format_number(-12.0), "-12");
    assert_eq!(format_number(0.0), "0");
    assert_eq!(format_number(-0.0), "0");
    assert_eq!(format_number(1e14), "100000000000000");
}

#[test]
fn format_fractions() {
    assert_eq!(format_number(0.5), "0.5");
    assert_eq!(format_number(1.0 / 3.0), "0.333333");
    assert_eq!(format_number(-2.25), "-2.25");
    assert_eq!(format_number(2.0000001), "2");
    assert_eq!(format_number(-0.0000001), "0");
    assert_eq!(format_number(1e15), "1000000000000000");
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rpn"))
}

#[test]
fn binary_evaluates_its_arguments() {
    let out = bin().args(["3", "4", "+", "2", "/"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3.5\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn binary_reports_an_argument_error() {
    let out = bin().args(["1", "0", "/"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim_end(), "error: division by zero");
}

#[test]
fn binary_reads_lines_from_stdin_and_goes_on_after_errors() {
    let mut child = bin()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"1 2 +\n\n   \n2 x\n1 3 /\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"), "3\n0.333333\n");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
        "error: bad token: x\n"
    );
}

#[test]
fn binary_all_ok_on_stdin_exits_zero() {
    let mut child = bin()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"2 3 ^\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "8");
}
