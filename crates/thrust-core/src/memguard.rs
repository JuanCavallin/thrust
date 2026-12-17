//! The memory guard: whether a proposed memory item (title, body, cited paths) may be stored at
//! all, before quarantine: no secrets, no instructions aimed at a model, no paths outside the
//! repo. Pure.
//!
//! Contract: the signature is final; [`check`] is a stub until the guard task fills it in.

/// `Ok` when the item may be stored, else why not.
pub fn check(title: &str, body: &str, paths: &[String]) -> Result<(), String> {
    let _ = (title, body, paths);
    Err("memguard::check is not implemented yet".to_owned())
}
