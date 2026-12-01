use super::exists;
use super::py::{LockfileKeys, ToolVersion};
use crate::*;

const SWIFT: Family = Family("swift");

pub struct SwiftToolchain;
static SWT_META: FacetMeta = FacetMeta {
    id: "swift.toolchain",
    layer: Layer::Toolchain,
    family: SWIFT,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for SwiftToolchain {
    fn meta(&self) -> &FacetMeta {
        &SWT_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        exists(root, "Package.swift").then(|| Detection {
            confidence: Confidence::Strong,
            evidence: vec!["Package.swift".into()],
        })
    }
    fn keys(&self) -> Option<&dyn KeyProvider> {
        Some(&ToolVersion(&["swift", "--version"]))
    }
}

pub struct SwiftPm;
static SPM_META: FacetMeta = FacetMeta {
    id: "swift.spm",
    layer: Layer::PackageManager,
    family: SWIFT,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for SwiftPm {
    fn meta(&self) -> &FacetMeta {
        &SPM_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        if !exists(root, "Package.swift") {
            return None;
        }
        let mut evidence = vec!["Package.swift".to_string()];
        if exists(root, "Package.resolved") {
            evidence.push("Package.resolved".into());
        }
        Some(Detection {
            confidence: Confidence::Exact,
            evidence,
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
}
impl Lifecycle for SwiftPm {
    fn warm_base(&self, ctx: &Ctx) -> Vec<Step> {
        vec![ctx.step("swift-resolve", &["swift", "package", "resolve"])]
    }
    fn on_fork(&self, _ctx: &Ctx) -> Vec<Step> {
        vec![] // the next `swift build` rebuilds the scrubbed module cache
    }
    fn health(&self, ctx: &Ctx) -> Vec<Step> {
        vec![ctx.step("swift-describe", &["swift", "package", "describe"])]
    }
}
/// `.build` is kept so forks build warm, except the clang module cache: its .pcm files record
/// their absolute path, and at a fork's path `swift build` fails with "was compiled with module
/// cache path …". Checked out dependencies, artifacts and intermediates survive the move.
impl PathPolicy for SwiftPm {
    fn fork_scrub(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        MODULE_CACHES.iter().map(|g| RelGlob((*g).into())).collect()
    }
    fn path_sensitive(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        MODULE_CACHES.iter().map(|g| RelGlob((*g).into())).collect()
    }
}
/// Swift Build (`.build/out`) and the native build system (`.build/<triple>/<config>`).
const MODULE_CACHES: &[&str] = &[".build/out/ModuleCache.noindex", ".build/*/*/ModuleCache"];
