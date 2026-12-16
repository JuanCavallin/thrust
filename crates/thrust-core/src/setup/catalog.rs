//! The plugin catalog: parsing `plugins/thrust-board/catalog.toml` and matching its entries to a
//! [`SetupReport`] (task `setup-catalog`).

use super::{Catalog, CatalogError, Recommendation, SetupReport};

/// Parse the catalog text (format: `docs/setup.md`).
/// Stub: filled by `setup-catalog`; refuses every catalog.
pub fn parse_catalog(text: &str) -> Result<Catalog, CatalogError> {
    let _ = text;
    Err(CatalogError {
        line: 0,
        message: "NOT_IMPLEMENTED: parse_catalog (task setup-catalog)".to_owned(),
    })
}

/// The entries for this report, in catalog order: every `always` and `warn` entry, and each
/// `stack` entry whose list names a detected stack or framework.
/// Stub: filled by `setup-catalog`; recommends nothing.
pub fn recommend(report: &SetupReport, catalog: &Catalog) -> Vec<Recommendation> {
    let _ = (report, catalog);
    Vec::new()
}
