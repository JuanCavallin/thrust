//! rle: run-length encoding with the count left out for runs of one.

pub fn encode(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let mut run = 1;
        while chars.peek() == Some(&c) {
            chars.next();
            run += 1;
        }
        if run > 1 {
            out.push_str(&run.to_string());
        }
        out.push(c);
    }
    out
}

pub fn decode(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut count = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            count.push(c);
        } else {
            let run = if count.is_empty() { 1 } else { count.parse().ok()? };
            if run == 0 {
                return None;
            }
            out.extend(std::iter::repeat(c).take(run));
            count.clear();
        }
    }
    if count.is_empty() {
        Some(out)
    } else {
        None
    }
}
