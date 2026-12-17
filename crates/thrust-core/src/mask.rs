//! Secret masking for text the board stores or sends on: notes, messages, run steps, a
//! session's last words and a pushed board. Pure.
//!
//! Contract: the signature is final. Until the masking task fills it in, [`mask_secrets`] returns
//! its input unchanged, so every caller is already wired.

use std::borrow::Cow;

/// `s` with anything that reads as a secret (API keys, tokens, private keys, passwords in URLs)
/// replaced by a marker; borrowed when nothing was masked.
pub fn mask_secrets(s: &str) -> Cow<'_, str> {
    Cow::Borrowed(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_borrowed_unchanged() {
        assert!(matches!(
            mask_secrets("cargo test"),
            Cow::Borrowed("cargo test")
        ));
    }
}
