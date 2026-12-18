//! One comparison against a version: `>=1.2.3`, `^0.4.0`, `~2.1.0`.

use crate::version::Version;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
    Caret,
    Tilde,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comparator {
    pub op: Op,
    pub version: Version,
}

impl Comparator {
    pub fn parse(s: &str) -> Result<Comparator, String> {
        let (op, rest) = [(">=", Op::Ge), ("<=", Op::Le), (">", Op::Gt), ("<", Op::Lt), ("=", Op::Eq), ("^", Op::Caret), ("~", Op::Tilde)]
            .into_iter()
            .find_map(|(prefix, op)| s.strip_prefix(prefix).map(|rest| (op, rest)))
            .unwrap_or((Op::Eq, s));
        Ok(Comparator { op, version: Version::parse(rest)? })
    }

    pub fn matches(&self, v: &Version) -> bool {
        let c = self.version;
        match self.op {
            Op::Eq => *v == c,
            Op::Gt => *v > c,
            Op::Ge => *v >= c,
            Op::Lt => *v < c,
            Op::Le => *v <= c,
            Op::Tilde => *v >= c && *v < Version::new(c.major, c.minor + 1, 0),
            Op::Caret => {
                let upper = if c.major > 0 {
                    Version::new(c.major + 1, 0, 0)
                } else if c.minor > 0 {
                    Version::new(0, c.minor + 1, 0)
                } else {
                    Version::new(0, 0, c.patch + 1)
                };
                *v >= c && *v < upper
            }
        }
    }
}
