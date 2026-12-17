Implement the `rpn` Rust crate in this repo (library in `src/lib.rs` and its modules, binary in
`src/main.rs`). No dependencies. `cargo test` must pass; add unit tests for each module.

1. `src/lexer.rs` (`pub mod lexer;` in `src/lib.rs`):
   `#[derive(Debug, Clone, PartialEq)] pub enum Token { Num(f64), Op(char) }` and
   `pub fn lex(input: &str) -> Result<Vec<Token>, String>`. Split the input on ASCII
   whitespace. A word that is exactly one of `+ - * / ^` is `Op`; any other word that
   `str::parse::<f64>` accepts and that is finite is `Num`; anything else is
   `Err(format!("bad token: {word}"))` for the first such word. Empty input gives `Ok(vec![])`.

2. `src/eval.rs` (`pub mod eval;`): `pub fn eval(tokens: &[Token]) -> Result<f64, String>`.
   Evaluate in reverse Polish order with a stack: `Num` pushes; `Op` pops `b` then `a` and pushes
   `a op b`, where `^` is `a.powf(b)`. Errors: popping an empty stack is
   `Err("stack underflow")`; `/` with `b == 0.0` is `Err("division by zero")`; a result that is
   not finite is `Err("not finite")`; at the end the stack must hold exactly one value, else
   `Err(format!("expected 1 value, found {n}"))` with `n` the stack's length.

3. `src/format.rs` (`pub mod format;`): `pub fn format_number(x: f64) -> String`. When `x` has
   no fractional part and `x.abs() < 1e15`, print it as an integer (`3`, `-12`; negative zero
   is `0`). Otherwise print it with 6 decimal places, then remove trailing zeros and a trailing
   `.` (`0.5`, `0.333333`, `-2.25`); if that leaves `-0`, print `0`.

4. `src/main.rs` (binary `rpn`): when there are command-line arguments, join them with spaces
   and evaluate that one expression; otherwise evaluate each line of standard input that is not
   empty after trimming. For each expression print `format_number(result)` and a newline to
   stdout, or `error: <message>` and a newline to stderr for a lex or eval error, and go on.
   Exit with code 0 when every expression succeeded, else 1.
