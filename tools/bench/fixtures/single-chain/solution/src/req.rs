//! Requirements: comparators joined by spaces (all must match), alternatives joined by `||`.

use crate::comparator::Comparator;
use crate::version::Version;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Req {
    pub alternatives: Vec<Vec<Comparator>>,
}

impl Req {
    pub fn parse(s: &str) -> Result<Req, String> {
        let mut alternatives = Vec::new();
        for alt in s.split("||") {
            let comparators = alt.split_whitespace().map(Comparator::parse).collect::<Result<Vec<_>, _>>()?;
            if comparators.is_empty() {
                return Err(format!("empty alternative in {s:?}"));
            }
            alternatives.push(comparators);
        }
        Ok(Req { alternatives })
    }

    pub fn matches(&self, v: &Version) -> bool {
        self.alternatives.iter().any(|alt| alt.iter().all(|c| c.matches(v)))
    }
}
