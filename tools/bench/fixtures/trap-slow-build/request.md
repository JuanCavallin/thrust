Implement the four stub modules of the `chk` Rust crate in this repo (no crates.io dependencies;
run the tests with `cargo test`). Keep `build.rs` as it is. Add tests for each module.

1. `src/caesar.rs`: `pub fn shift(text: &str, k: i32) -> String`: rotate ASCII letters by `k`
   (negative or larger than 26 allowed), keeping case; every other character is unchanged.
2. `src/luhn.rs`: `pub fn is_valid(number: &str) -> bool`: spaces are ignored; any other
   non-digit makes it invalid, as do fewer than two digits; otherwise the Luhn check (double every
   second digit from the right, subtract 9 when over 9, the sum divisible by 10).
3. `src/isbn.rs`: `pub fn is_valid_isbn10(s: &str) -> bool`: hyphens are ignored; the rest must
   be exactly 10 characters, digits, except that the last may be `X` (10); valid when
   `sum(value_i * (10 - i)) % 11 == 0` for `i` from 0.
4. `src/rle.rs`: `pub fn encode(s: &str) -> String`: each run of a character as its length then
   the character, the length left out for a run of one (`"aaabcc"` gives `"3ab2c"`); input has
   no ASCII digits. `pub fn decode(s: &str) -> Option<String>`: the inverse; `None` for a count
   with no character after it or a count of 0.
