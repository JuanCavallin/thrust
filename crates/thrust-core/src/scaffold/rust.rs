//! Rust module reachability: which file declares a new file, and which new files nothing
//! declares. Pure.
//!
//! Contract: the types are final; both functions are stubs until the scaffold task fills them in.

/// What is known about one source file: its path and the modules it declares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
    pub path: String,
    pub declares: Vec<String>,
}

/// The file that must declare `new_file` as a module, among `files`.
pub fn declaring_parent(_files: &[String], _new_file: &str) -> Option<String> {
    None
}

/// The `created` files no declared module reaches.
pub fn unreachable_files(_files: &[FileFacts], _created: &[String]) -> Vec<String> {
    Vec::new()
}
