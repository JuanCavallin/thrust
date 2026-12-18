//! luhn: the Luhn mod-10 check.

pub fn is_valid(number: &str) -> bool {
    let mut digits = Vec::new();
    for c in number.chars() {
        match c {
            ' ' => {}
            '0'..='9' => digits.push(c as u32 - '0' as u32),
            _ => return false,
        }
    }
    if digits.len() < 2 {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| if i % 2 == 1 { if d * 2 > 9 { d * 2 - 9 } else { d * 2 } } else { d })
        .sum();
    sum % 10 == 0
}
