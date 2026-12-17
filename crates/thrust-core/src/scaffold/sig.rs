//! Parsing of Rust signatures from a plan's `interfaces`. Pure.
//!
//! Contract: the types are final; [`parse_sig`] is a stub until the signature task fills it in.

/// A parsed Rust function signature.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RustSig {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub ret: Option<String>,
    pub is_pub: bool,
}

/// Why a signature did not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigError(pub String);

impl std::fmt::Display for SigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SigError {}

/// Parses one Rust function signature.
pub fn parse_sig(_src: &str) -> Result<RustSig, SigError> {
    Err(SigError("sig::parse_sig is not implemented yet".to_owned()))
}
