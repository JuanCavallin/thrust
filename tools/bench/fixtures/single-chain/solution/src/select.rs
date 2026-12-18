//! Picking versions that satisfy a requirement.

use crate::req::Req;
use crate::version::Version;

fn satisfying(versions: &[&str], req: &str) -> Result<Vec<Version>, String> {
    let req = Req::parse(req)?;
    let mut out = Vec::new();
    for s in versions {
        let v = Version::parse(s)?;
        if req.matches(&v) {
            out.push(v);
        }
    }
    Ok(out)
}

pub fn max_satisfying(versions: &[&str], req: &str) -> Result<Option<Version>, String> {
    Ok(satisfying(versions, req)?.into_iter().max())
}

pub fn min_satisfying(versions: &[&str], req: &str) -> Result<Option<Version>, String> {
    Ok(satisfying(versions, req)?.into_iter().min())
}
