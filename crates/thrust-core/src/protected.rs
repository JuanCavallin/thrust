//! The paths no worker may write: agent config, the board's own files and git internals. The
//! one definition behind the gate's containment (`gate::contain`) and the memory guard
//! ([`crate::memguard`]), so a memory cannot steer workers toward a path the gate refuses (or
//! the reverse).

/// Directories no worker may write, at any depth.
pub const PROTECTED_DIRS: [&str; 5] = [".git", ".claude", ".codex", ".agents", ".thrust"];

/// Files no worker may write, matched by file name.
pub const PROTECTED_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
