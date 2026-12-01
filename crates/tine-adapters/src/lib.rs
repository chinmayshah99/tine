//! Layered adapters ("facets").
//!
//! A `Facet` is identity + detection only. Behaviour is split into small capability traits
//! (`Lifecycle`, `EnvProvider`, `PathPolicy`, `KeyProvider`, `WorkspaceProvider`) exposed
//! through accessors that default to `None`. Facets return plain data (`Step`, `KeySpec`);
//! they never run anything.

pub mod config;
pub mod facets;
pub mod resolve;

use serde::Serialize;
use std::path::{Path, PathBuf};
use tine_core::plan::{EnvVar, KeySpec, RelGlob, Step};

pub use config::{RepoConfig, CONFIG_FILE};
pub use resolve::{resolve, resolve_skipping, AdapterError, ResolvedFacet, Stack};

/// Layers grow over time (Linter, Service, ...), so the enum is non-exhaustive.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Layer {
    Toolchain,
    PackageManager,
    BuildSystem,
    TestRunner,
    Linter,
    Service,
}

/// Ecosystem family ("py", "js", "go"...). An open set, not an enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct Family(pub &'static str);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Platforms {
    All,
    MacOnly,
}

/// A requirement on another facet being resolved at the same root or an ancestor root.
#[derive(Debug, Clone, Copy)]
pub struct FacetReq {
    pub layer: Layer,
    pub family: Family,
}

#[derive(Debug, Clone)]
pub struct FacetMeta {
    pub id: &'static str,
    pub layer: Layer,
    pub family: Family,
    pub platforms: Platforms,
    pub requires: &'static [FacetReq],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Confidence {
    Weak = 40,
    Strong = 80,
    Exact = 100,
}

#[derive(Debug, Clone, Serialize)]
pub struct Detection {
    pub confidence: Confidence,
    /// Files (relative to the facet root) that triggered detection; hashed into the recipe.
    pub evidence: Vec<String>,
}

/// Context handed to capability methods. Read-only.
pub struct Ctx<'a> {
    /// The facet's project root (absolute, inside a base or fork).
    pub root: &'a Path,
    /// The base/fork root (absolute).
    pub tree: &'a Path,
    /// `$TINE_HOME/shared`
    pub shared: &'a Path,
    pub detection: &'a Detection,
}

impl Ctx<'_> {
    /// Root path relative to the tree, for `Step::cwd`.
    pub fn rel_root(&self) -> String {
        let r = self.root.strip_prefix(self.tree).unwrap_or(Path::new("."));
        if r.as_os_str().is_empty() {
            ".".into()
        } else {
            r.to_string_lossy().into_owned()
        }
    }
    pub fn shared_dir(&self, name: &str) -> PathBuf {
        self.shared.join(name)
    }
    pub fn step(&self, id: &str, argv: &[&str]) -> Step {
        Step::new(id, argv).cwd(self.rel_root())
    }
}

pub trait Facet: Send + Sync + 'static {
    fn meta(&self) -> &FacetMeta;
    fn detect(&self, root: &Path) -> Option<Detection>;
    fn keys(&self) -> Option<&dyn KeyProvider> {
        None
    }
    fn env(&self) -> Option<&dyn EnvProvider> {
        None
    }
    fn lifecycle(&self) -> Option<&dyn Lifecycle> {
        None
    }
    fn paths(&self) -> Option<&dyn PathPolicy> {
        None
    }
    fn workspace(&self) -> Option<&dyn WorkspaceProvider> {
        None
    }
    fn preflight(&self) -> Option<&dyn Preflight> {
        None
    }
}

/// A problem found before any work starts, with how to fix it.
#[derive(Debug, Clone, Serialize)]
pub struct Problem {
    pub facet: String,
    pub root: String,
    pub message: String,
    pub fix: String,
}

/// Facet-specific checks run before a base is built (tool versions, required config).
pub trait Preflight: Send + Sync {
    fn check(&self, ctx: &Ctx) -> Vec<String>;
}

/// Does `version` (e.g. "0.4.22") satisfy a PEP 440-style spec (e.g. "==0.12.2", ">=0.5,<1")?
/// Unknown operators are treated as satisfied (never block on a spec we cannot read).
pub fn version_satisfies(version: &str, spec: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim()
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .take(4)
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    }
    fn cmp(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
        let n = a.len().max(b.len());
        (0..n)
            .map(|i| a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0)))
            .find(|o| o.is_ne())
            .unwrap_or(std::cmp::Ordering::Equal)
    }
    let v = parts(version);
    spec.split(',').all(|clause| {
        let c = clause.trim();
        let (op, rest) = ["==", ">=", "<=", "~=", "!=", ">", "<"]
            .iter()
            .find_map(|op| c.strip_prefix(op).map(|r| (*op, r)))
            .unwrap_or(("==", c));
        let want = parts(rest.trim_end_matches(".*"));
        use std::cmp::Ordering::*;
        match op {
            "==" if rest.ends_with(".*") => v.iter().zip(&want).all(|(a, b)| a == b),
            "==" => cmp(&v, &want) == Equal,
            "!=" => cmp(&v, &want) != Equal,
            ">=" => cmp(&v, &want) != Less,
            "<=" => cmp(&v, &want) != Greater,
            ">" => cmp(&v, &want) == Greater,
            "<" => cmp(&v, &want) == Less,
            "~=" => {
                cmp(&v, &want) != Less
                    && v.first() == want.first()
                    && (want.len() < 3 || v.get(1) == want.get(1))
            }
            _ => true,
        }
    })
}

pub trait KeyProvider: Send + Sync {
    fn key_inputs(&self, ctx: &Ctx) -> KeySpec;
}

pub trait EnvProvider: Send + Sync {
    fn env(&self, ctx: &Ctx) -> Vec<EnvVar>;
}

pub trait Lifecycle: Send + Sync {
    fn warm_base(&self, ctx: &Ctx) -> Vec<Step>;
    fn on_fork(&self, ctx: &Ctx) -> Vec<Step>;
    fn health(&self, _ctx: &Ctx) -> Vec<Step> {
        vec![]
    }
}

pub trait PathPolicy: Send + Sync {
    /// Paths deleted from a fork right after cloning (they will be rebuilt by `on_fork`).
    fn fork_scrub(&self, ctx: &Ctx) -> Vec<RelGlob>;
    /// Outputs known to embed absolute paths.
    fn path_sensitive(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        vec![]
    }
}

pub trait WorkspaceProvider: Send + Sync {
    /// Member roots (relative to the workspace root) owned by this workspace.
    fn members(&self, root: &Path) -> Vec<PathBuf>;
}

/// The capabilities a facet declares, for display (`tine detect`, UI).
pub fn capability_names(f: &dyn Facet) -> Vec<&'static str> {
    let mut v = vec![];
    if f.keys().is_some() {
        v.push("keys");
    }
    if f.env().is_some() {
        v.push("env");
    }
    if f.lifecycle().is_some() {
        v.push("lifecycle");
    }
    if f.paths().is_some() {
        v.push("paths");
    }
    if f.workspace().is_some() {
        v.push("workspace");
    }
    v
}
