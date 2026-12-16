//! Stack, verify-command and Claude-asset detection over a [`RepoListing`] (task `setup-detect`).

use super::{RepoListing, SetupReport};

/// Detect the stacks, verify command and Claude assets of a listing.
/// Stub: filled by `setup-detect`; returns an empty report.
pub fn detect(listing: &RepoListing) -> SetupReport {
    let _ = listing;
    SetupReport::default()
}
