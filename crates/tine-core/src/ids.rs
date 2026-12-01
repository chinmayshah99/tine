use std::fmt;

/// A new time-ordered id (UUIDv7) as a string.
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NameError {
    #[error("fork name must be 2-40 chars of a-z, 0-9 and '-', start with a letter and not end with '-': {0:?}")]
    Invalid(String),
    #[error("fork name {0:?} is reserved")]
    Reserved(String),
}

const RESERVED: &[&str] = &[
    "base",
    "main",
    "integration",
    "trash",
    "tmp",
    "con",
    "nul",
    "prn",
    "aux",
];

/// A validated fork name. Also used as a DNS label and a git branch suffix.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ForkName(String);

impl ForkName {
    pub fn parse(s: &str) -> Result<Self, NameError> {
        let b = s.as_bytes();
        let ok = (2..=40).contains(&b.len())
            && b[0].is_ascii_lowercase()
            && *b.last().unwrap() != b'-'
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
        if !ok {
            return Err(NameError::Invalid(s.to_string()));
        }
        if RESERVED.contains(&s) {
            return Err(NameError::Reserved(s.to_string()));
        }
        Ok(Self(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn branch(&self) -> String {
        format!("tine/{}", self.0)
    }
}

impl TryFrom<String> for ForkName {
    type Error = NameError;
    fn try_from(s: String) -> Result<Self, NameError> {
        Self::parse(&s)
    }
}
impl From<ForkName> for String {
    fn from(n: ForkName) -> String {
        n.0
    }
}
impl fmt::Display for ForkName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        for ok in ["ab", "agent-1", "a1b2", "fix-login-bug"] {
            assert!(ForkName::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["a", "1abc", "ab-", "Ab", "a_b", "a.b", "", &"a".repeat(41)] {
            assert!(ForkName::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(
            ForkName::parse("main"),
            Err(NameError::Reserved("main".into()))
        );
    }
}
