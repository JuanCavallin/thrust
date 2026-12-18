Grow the `calc` calculator in this repo (source in `src/calc/`, tests in `tests/`, run with
`python -m pytest -q`) into a small expression language, feature by feature, each building on
the last. Standard library only. Add tests as you go. `calc.evaluate(text)` keeps working as an
alias of `run` (its errors stay `ValueError`s).

1. Errors: `calc.CalcError(message, line, col)`, a `ValueError` with `.message`, `.line`,
   `.col` (1-based), text `line L, col C: message`. Every error below is one.
2. Lexer, `calc.lexer.tokenize(source) -> list[Token]`, `Token(kind, value, line, col)`, kinds
   `number` (`\d+` int or `\d+\.\d+` float), `string` (`"..."`, escapes `\" \\ \n \t`, value
   unescaped), `name` (`[A-Za-z_][A-Za-z0-9_]*`), `keyword` (`let fn if then else and or not
   true false`), `op` (`// == != <= >= + - * / % ^ ( ) [ ] , = < > ;`, longest first), `newline`
   (value `"\n"`), and a final `eof` (value None, just past the last character). Spaces, tabs and
   `#` comments are skipped. Errors: `unexpected character 'c'` (at it),
   `unterminated string` (at the opening quote; a string ends at its line), `bad escape \q`
   (at the backslash).
3. Parser: a program is statements separated by newlines or `;` (blank ones allowed):
   `let NAME = expr`, `NAME = expr`, `fn NAME(params) = expr`, or an expression; an expression
   ends at the end of its line. Precedence, lowest first: `if c then a else b`; `or`; `and`;
   `not`; comparisons `== != < <= > >=` (`a < b < c` is `chained comparison`, at the second
   operator); `+ -`; `* / // %`; unary `-`; `^` (right-associative, its exponent may be negated:
   `-2 ^ 2 == -4`, `2 ^ -1 == 0.5`); calls `f(a, b)` and indexing `x[i]`; then numbers, strings,
   `true`/`false`, names, `(expr)`, lists `[a, b]` and `if` expressions. A syntax error is
   `unexpected 'tok'` at the token, `unexpected end of input` / `unexpected end of line` /
   `unexpected string`; a repeated parameter is `duplicate parameter p` at it.
4. Arithmetic: ints and floats (bools are not numbers). `/` always gives a float; `//` and `%`
   floor like Python; `^` is `**` (int for int and non-negative int). Zero divisors and `0 ^ -1`
   are `division by zero` at the operator. Other operand types: `cannot apply OP to T and U`,
   `cannot add T and U`, `cannot multiply T and U`, `cannot negate T`, with type names `int float
   str bool list function`.
5. Variables: `run(source)` runs in a fresh `Interpreter` and returns the last statement's value
   (`let`/assignment give the value, `fn` the function, an empty program None).
   `Interpreter().run(source)` keeps globals across calls. `let` defines or redefines; `NAME =`
   needs an existing variable (`undefined variable NAME`, at the name); builtins can be shadowed
   by `let` but `cannot assign to builtin NAME`. Reading an unknown name is
   `undefined variable NAME` at it.
6. Strings and lists: `+` concatenates same types, `*` repeats with an int on either side,
   indexing with an int (negative from the end) on a str or list: `index out of range`,
   `index must be int, got T`, `cannot index T` (all at the `[`). `== !=` work on every type
   (numbers compare across int/float, `true != 1`, lists element-wise); `< <= > >=` only
   number/number or str/str, else `cannot compare T and U`.
7. Logic: `and`, `or` short-circuit and `not`; operands and `if` conditions must be bools,
   `expected bool, got T` at the `and`/`or`/`not`/`if` token.
8. Builtins (shadowable): `abs`, `min`/`max` (one or more numbers or strings, or one list;
   `min of empty list`), `round(x)` (int, Python rounding) / `round(x, n)` (float), `len`
   (str or list), `str(x)` (as `show`), `num(s)` (`-?\d+` int, `-?\d+\.\d+` float, numbers pass
   through, else `cannot convert "s" to a number`), `sum(list)`, `range(n)` / `range(a, b)`,
   `map(f, list)`, `filter(f, list)` (`f` must return a bool, `filter function must return bool,
   got T`). Wrong argument counts: `wrong number of arguments to NAME: expected N, got M`
   (`N or more` for variadic, `N to M` for ranges). Bad argument types: `abs expects numbers,
   got T`, `len expects str or list, got T`, `sum expects a list, got T`. Call errors are at the
   call's `(`.
9. User functions: `fn f(a, b) = expr` closes over the scope it is defined in (lexically,
   live), parameters shadow outer names, recursion allowed up to depth 100 (deeper:
   `recursion too deep`); `not callable: T`; `wrong number of arguments to f: expected N, got M`.
10. Output: `calc.show(value)`: ints and floats by `repr`, `true`/`false`, a top-level string
    raw, strings inside lists as JSON strings, lists `[1, "a", [true]]`, `<fn f>`,
    `<builtin len>`, None as `""`. `calc.format_error(source, err)`: the error text, its source
    line, and a `^` under its column, joined by newlines. CLI `python -m calc FILE` or
    `python -m calc -e SOURCE` (exactly one, else usage exit 2) prints `show` of the result when
    not None and exits 0; a `CalcError` prints `format_error` to stderr and exits 1.
