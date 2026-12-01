use super::exists;
use super::js::expand_globs;
use super::py::{LockfileKeys, ToolVersion};
use crate::*;

const GO: Family = Family("go");

pub struct GoToolchain;
static GOT_META: FacetMeta = FacetMeta {
    id: "go.toolchain",
    layer: Layer::Toolchain,
    family: GO,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for GoToolchain {
    fn meta(&self) -> &FacetMeta {
        &GOT_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        exists(root, "go.mod").then(|| Detection {
            confidence: Confidence::Strong,
            evidence: vec!["go.mod".into()],
        })
    }
    fn keys(&self) -> Option<&dyn KeyProvider> {
        Some(&ToolVersion(&["go", "version"]))
    }
}

pub struct GoMod;
static GOMOD_META: FacetMeta = FacetMeta {
    id: "go.mod",
    layer: Layer::PackageManager,
    family: GO,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for GoMod {
    fn meta(&self) -> &FacetMeta {
        &GOMOD_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        if exists(root, "go.work") {
            return Some(Detection {
                confidence: Confidence::Exact,
                evidence: vec!["go.work".into()],
            });
        }
        if exists(root, "go.mod") {
            let mut ev = vec!["go.mod".to_string()];
            if exists(root, "go.sum") {
                ev.push("go.sum".into());
            }
            return Some(Detection {
                confidence: Confidence::Exact,
                evidence: ev,
            });
        }
        None
    }
    fn keys(&self) -> Option<&dyn KeyProvider> {
        Some(&LockfileKeys)
    }
    fn env(&self) -> Option<&dyn EnvProvider> {
        Some(self)
    }
    fn lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }
    fn workspace(&self) -> Option<&dyn WorkspaceProvider> {
        Some(self)
    }
}
impl EnvProvider for GoMod {
    fn env(&self, ctx: &Ctx) -> Vec<EnvVar> {
        vec![
            EnvVar::new("GOMODCACHE", ctx.shared_dir("gomod").to_string_lossy()),
            EnvVar::new("GOCACHE", ctx.shared_dir("gobuild").to_string_lossy()),
            EnvVar::new("GOFLAGS", "-trimpath -mod=readonly"),
        ]
    }
}
impl Lifecycle for GoMod {
    fn warm_base(&self, ctx: &Ctx) -> Vec<Step> {
        vec![ctx.step("go-mod-download", &["go", "mod", "download"])]
    }
    fn on_fork(&self, _ctx: &Ctx) -> Vec<Step> {
        vec![] // shared GOMODCACHE + GOCACHE; nothing per fork
    }
    fn health(&self, ctx: &Ctx) -> Vec<Step> {
        vec![ctx.step("go-list", &["go", "list", "-m"])]
    }
}
impl WorkspaceProvider for GoMod {
    fn members(&self, root: &Path) -> Vec<PathBuf> {
        let Ok(s) = std::fs::read_to_string(root.join("go.work")) else {
            return vec![];
        };
        let mut pats = vec![];
        let mut in_block = false;
        for line in s.lines() {
            let t = line.trim();
            if t.starts_with("use (") {
                in_block = true;
            } else if in_block && t == ")" {
                in_block = false;
            } else if in_block {
                pats.push(t.to_string());
            } else if let Some(p) = t.strip_prefix("use ") {
                pats.push(p.trim().to_string());
            }
        }
        expand_globs(root, &pats)
            .into_iter()
            .filter(|p| p.as_os_str() != ".")
            .collect()
    }
}
