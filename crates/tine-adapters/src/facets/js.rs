use super::py::{LockfileKeys, ToolVersion};
use super::{exists, first_existing};
use crate::*;
use tine_core::plan::StepCond;

const JS: Family = Family("js");

pub struct Node;
static NODE_META: FacetMeta = FacetMeta {
    id: "js.node",
    layer: Layer::Toolchain,
    family: JS,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for Node {
    fn meta(&self) -> &FacetMeta {
        &NODE_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        if let Some(e) = first_existing(root, &[".nvmrc", ".node-version"]) {
            return Some(Detection {
                confidence: Confidence::Exact,
                evidence: vec![e],
            });
        }
        exists(root, "package.json").then(|| Detection {
            confidence: Confidence::Strong,
            evidence: vec!["package.json".into()],
        })
    }
    fn keys(&self) -> Option<&dyn KeyProvider> {
        Some(&ToolVersion(&["node", "--version"]))
    }
}

/// Shared: workspace members from package.json "workspaces" (npm/yarn style).
fn package_json_workspaces(root: &Path) -> Vec<PathBuf> {
    let Ok(s) = std::fs::read_to_string(root.join("package.json")) else {
        return vec![];
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else {
        return vec![];
    };
    let pats: Vec<String> = match v.get("workspaces") {
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        Some(serde_json::Value::Object(o)) => o
            .get("packages")
            .and_then(|p| p.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        _ => vec![],
    };
    expand_globs(root, &pats)
}

pub(crate) fn expand_globs(root: &Path, pats: &[String]) -> Vec<PathBuf> {
    let mut out = vec![];
    for p in pats {
        if p.starts_with('!') {
            continue;
        }
        let full = root.join(p).to_string_lossy().into_owned();
        if let Ok(paths) = glob::glob(&full) {
            for m in paths.flatten() {
                if m.is_dir() {
                    if let Ok(rel) = m.strip_prefix(root) {
                        out.push(rel.to_path_buf());
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

// ---------------- npm ----------------
pub struct Npm;
static NPM_META: FacetMeta = FacetMeta {
    id: "js.npm",
    layer: Layer::PackageManager,
    family: JS,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for Npm {
    fn meta(&self) -> &FacetMeta {
        &NPM_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        exists(root, "package-lock.json").then(|| Detection {
            confidence: Confidence::Exact,
            evidence: vec!["package-lock.json".into()],
        })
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
impl EnvProvider for Npm {
    fn env(&self, ctx: &Ctx) -> Vec<EnvVar> {
        vec![
            EnvVar::new("npm_config_cache", ctx.shared_dir("npm").to_string_lossy()),
            EnvVar::new("npm_config_fund", "false"),
            EnvVar::new("npm_config_audit", "false"),
        ]
    }
}
impl Lifecycle for Npm {
    fn warm_base(&self, ctx: &Ctx) -> Vec<Step> {
        vec![ctx.step("npm-ci", &["npm", "ci", "--no-fund", "--no-audit"])]
    }
    fn on_fork(&self, ctx: &Ctx) -> Vec<Step> {
        // npm's .bin links are relative, so a cloned node_modules works as is.
        vec![ctx
            .step("npm-ci-offline", &["npm", "ci", "--offline"])
            .offline()
            .when(StepCond::IfMissing("node_modules".into()))]
    }
    fn health(&self, ctx: &Ctx) -> Vec<Step> {
        // Fails if node_modules does not match package-lock.json.
        vec![ctx
            .step("npm-ls", &["npm", "ls", "--offline", "--depth=0"])
            .offline()]
    }
}
impl WorkspaceProvider for Npm {
    fn members(&self, root: &Path) -> Vec<PathBuf> {
        package_json_workspaces(root)
    }
}

// ---------------- pnpm ----------------
pub struct Pnpm;
static PNPM_META: FacetMeta = FacetMeta {
    id: "js.pnpm",
    layer: Layer::PackageManager,
    family: JS,
    platforms: Platforms::All,
    requires: &[],
};
impl Pnpm {
    fn store(ctx: &Ctx) -> String {
        ctx.shared_dir("pnpm-store").to_string_lossy().into_owned()
    }
}
impl Facet for Pnpm {
    fn meta(&self) -> &FacetMeta {
        &PNPM_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        exists(root, "pnpm-lock.yaml").then(|| Detection {
            confidence: Confidence::Exact,
            evidence: vec!["pnpm-lock.yaml".into()],
        })
    }
    fn keys(&self) -> Option<&dyn KeyProvider> {
        Some(&LockfileKeys)
    }
    fn lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }
    fn paths(&self) -> Option<&dyn PathPolicy> {
        Some(self)
    }
    fn workspace(&self) -> Option<&dyn WorkspaceProvider> {
        Some(self)
    }
}
impl Lifecycle for Pnpm {
    fn warm_base(&self, ctx: &Ctx) -> Vec<Step> {
        let s = Self::store(ctx);
        vec![ctx.step(
            "pnpm-install",
            &["pnpm", "install", "--frozen-lockfile", "--store-dir", &s],
        )]
    }
    fn on_fork(&self, ctx: &Ctx) -> Vec<Step> {
        // .modules.yaml records absolute paths, so always re-link (fast and offline).
        let s = Self::store(ctx);
        vec![ctx
            .step(
                "pnpm-install-offline",
                &[
                    "pnpm",
                    "install",
                    "--offline",
                    "--frozen-lockfile",
                    "--store-dir",
                    &s,
                ],
            )
            .offline()]
    }
    fn health(&self, ctx: &Ctx) -> Vec<Step> {
        let s = Self::store(ctx);
        // Verifies the installed tree against the lockfile without network.
        vec![ctx
            .step(
                "pnpm-verify",
                &[
                    "pnpm",
                    "install",
                    "--offline",
                    "--frozen-lockfile",
                    "--lockfile-only",
                    "--store-dir",
                    &s,
                ],
            )
            .offline()]
    }
}
impl PathPolicy for Pnpm {
    fn fork_scrub(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        vec![]
    }
    fn path_sensitive(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        vec![RelGlob("node_modules/.modules.yaml".into())]
    }
}
impl WorkspaceProvider for Pnpm {
    fn members(&self, root: &Path) -> Vec<PathBuf> {
        let Ok(s) = std::fs::read_to_string(root.join("pnpm-workspace.yaml")) else {
            return package_json_workspaces(root);
        };
        // Minimal YAML reading: list items under `packages:`.
        let mut pats = vec![];
        let mut in_pk = false;
        for line in s.lines() {
            let t = line.trim();
            if t.starts_with("packages:") {
                in_pk = true;
                continue;
            }
            if in_pk {
                if let Some(item) = t.strip_prefix("- ") {
                    pats.push(item.trim_matches(|c| c == '"' || c == '\'').to_string());
                } else if !t.is_empty() && !t.starts_with('#') {
                    in_pk = false;
                }
            }
        }
        expand_globs(root, &pats)
    }
}

// ---------------- next ----------------
pub struct Next;
static NEXT_META: FacetMeta = FacetMeta {
    id: "js.next",
    layer: Layer::BuildSystem,
    family: JS,
    platforms: Platforms::All,
    requires: &[FacetReq {
        layer: Layer::PackageManager,
        family: JS,
    }],
};
impl Facet for Next {
    fn meta(&self) -> &FacetMeta {
        &NEXT_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        first_existing(
            root,
            &[
                "next.config.js",
                "next.config.mjs",
                "next.config.ts",
                "next.config.cjs",
            ],
        )
        .map(|e| Detection {
            confidence: Confidence::Exact,
            evidence: vec![e],
        })
    }
    fn paths(&self) -> Option<&dyn PathPolicy> {
        Some(self)
    }
}
impl PathPolicy for Next {
    fn fork_scrub(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        // Keep the cloned .next/cache (warm); drop server artifacts from the base's last run.
        vec![
            RelGlob(".next/server".into()),
            RelGlob(".next/trace".into()),
        ]
    }
    fn path_sensitive(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        vec![RelGlob(".next/cache".into())]
    }
}
