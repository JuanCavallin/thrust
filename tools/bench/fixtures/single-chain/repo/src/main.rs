//! The semverlite command: a placeholder until the library exists.

fn usage() -> &'static str {
    "usage: semverlite (library under construction)"
}

fn main() {
    println!("{}", usage());
}

#[cfg(test)]
mod tests {
    #[test]
    fn usage_names_the_crate() {
        assert!(super::usage().contains("semverlite"));
    }
}
