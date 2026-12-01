//! Plan types: adapters produce these as data, `tine-exec` runs them.

use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvVar {
    pub key: String,
    pub value: String,
}

impl EnvVar {
    pub fn new(k: impl Into<String>, v: impl Into<String>) -> Self {
        Self {
            key: k.into(),
            value: v.into(),
        }
    }
}

/// A path or glob relative to a facet root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelGlob(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetPolicy {
    Allowed,
    OfflinePreferred,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepCond {
    Always,
    /// Run only if this relative path does not exist.
    IfMissing(String),
}

/// One command to run. Pure data: printable, hashable, cacheable later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    pub argv: Vec<String>,
    /// Working directory relative to the fork/base root.
    pub cwd: String,
    pub env: Vec<EnvVar>,
    /// Variables copied from the caller's env (allowlist).
    pub inherit_env: Vec<String>,
    #[serde(with = "secs")]
    pub timeout: Duration,
    pub network: NetPolicy,
    pub cacheable: bool,
    pub when: StepCond,
}

impl Step {
    pub fn new(id: impl Into<String>, argv: &[&str]) -> Self {
        Self {
            id: id.into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: ".".into(),
            env: vec![],
            inherit_env: vec![],
            timeout: Duration::from_secs(600),
            network: NetPolicy::Allowed,
            cacheable: false,
            when: StepCond::Always,
        }
    }
    pub fn cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = cwd.into();
        self
    }
    pub fn env(mut self, k: &str, v: impl Into<String>) -> Self {
        self.env.push(EnvVar::new(k, v));
        self
    }
    pub fn offline(mut self) -> Self {
        self.network = NetPolicy::OfflinePreferred;
        self
    }
    pub fn when(mut self, c: StepCond) -> Self {
        self.when = c;
        self
    }
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }
}

/// Inputs that define a cache key (filled in further in Phase 3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeySpec {
    pub files: Vec<RelGlob>,
    pub env: Vec<String>,
    pub tool_versions: Vec<Vec<String>>,
}

mod secs {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;
    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_secs())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        Ok(Duration::from_secs(u64::deserialize(d)?))
    }
}
