use super::{exists, first_existing};
use crate::*;
use tine_core::plan::StepCond;

const PY: Family = Family("py");

pub struct Python;
static PYTHON_META: FacetMeta = FacetMeta {
    id: "py.python",
    layer: Layer::Toolchain,
    family: PY,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for Python {
    fn meta(&self) -> &FacetMeta {
        &PYTHON_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        if let Some(e) = first_existing(root, &[".python-version"]) {
            return Some(Detection {
                confidence: Confidence::Exact,
                evidence: vec![e],
            });
        }
        first_existing(root, &["pyproject.toml", "requirements.txt", "setup.py"]).map(|e| {
            Detection {
                confidence: Confidence::Strong,
                evidence: vec![e],
            }
        })
    }
    fn keys(&self) -> Option<&dyn KeyProvider> {
        Some(&ToolVersion(&["python3", "--version"]))
    }
}

/// Shared: a facet whose key is a tool's version output.
pub(crate) struct ToolVersion(pub &'static [&'static str]);
impl KeyProvider for ToolVersion {
    fn key_inputs(&self, ctx: &Ctx) -> KeySpec {
        KeySpec {
            files: ctx
                .detection
                .evidence
                .iter()
                .map(|e| RelGlob(e.clone()))
                .collect(),
            env: vec![],
            tool_versions: vec![self.0.iter().map(|s| s.to_string()).collect()],
        }
    }
}

/// Shared: key = the detection evidence files (lockfiles).
pub(crate) struct LockfileKeys;
impl KeyProvider for LockfileKeys {
    fn key_inputs(&self, ctx: &Ctx) -> KeySpec {
        KeySpec {
            files: ctx
                .detection
                .evidence
                .iter()
                .map(|e| RelGlob(e.clone()))
                .collect(),
            ..Default::default()
        }
    }
}

/// Shared: `.venv` embeds absolute paths, so it is scrubbed from forks and rebuilt.
pub(crate) struct VenvPolicy;
impl PathPolicy for VenvPolicy {
    fn fork_scrub(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        vec![RelGlob(".venv".into())]
    }
    fn path_sensitive(&self, _ctx: &Ctx) -> Vec<RelGlob> {
        vec![RelGlob(".venv".into())]
    }
}

/// Shared health check for any venv-based package manager.
fn venv_health(ctx: &Ctx) -> Vec<Step> {
    vec![ctx.step(
        "venv-health",
        &[".venv/bin/python", "-c", "import sys; sys.exit(0)"],
    )]
}

// ---------------- uv ----------------
pub struct Uv;
static UV_META: FacetMeta = FacetMeta {
    id: "py.uv",
    layer: Layer::PackageManager,
    family: PY,
    platforms: Platforms::All,
    requires: &[],
};
impl Facet for Uv {
    fn meta(&self) -> &FacetMeta {
        &UV_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        exists(root, "uv.lock").then(|| Detection {
            confidence: Confidence::Exact,
            evidence: vec!["uv.lock".into()],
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
    fn paths(&self) -> Option<&dyn PathPolicy> {
        Some(&VenvPolicy)
    }
    fn preflight(&self) -> Option<&dyn Preflight> {
        Some(self)
    }
}

/// `[tool.uv] required-version` from pyproject.toml, or `required-version` from uv.toml.
fn uv_required_version(root: &Path) -> Option<String> {
    let from_pyproject = std::fs::read_to_string(root.join("pyproject.toml"))
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
        .and_then(|t| {
            t.get("tool")?
                .get("uv")?
                .get("required-version")?
                .as_str()
                .map(String::from)
        });
    from_pyproject.or_else(|| {
        std::fs::read_to_string(root.join("uv.toml"))
            .ok()
            .and_then(|s| s.parse::<toml::Table>().ok())
            .and_then(|t| t.get("required-version")?.as_str().map(String::from))
    })
}

impl Preflight for Uv {
    fn check(&self, ctx: &Ctx) -> Vec<String> {
        let Some(spec) = uv_required_version(ctx.root) else {
            return vec![];
        };
        let Ok(out) = std::process::Command::new("uv").arg("--version").output() else {
            return vec![];
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let ver = text.split_whitespace().nth(1).unwrap_or("").to_string();
        if !ver.is_empty() && !crate::version_satisfies(&ver, &spec) {
            return vec![format!(
                "this project requires uv {spec}, but uv on PATH is {ver}"
            )];
        }
        vec![]
    }
}

impl EnvProvider for Uv {
    fn env(&self, ctx: &Ctx) -> Vec<EnvVar> {
        vec![
            EnvVar::new("UV_CACHE_DIR", ctx.shared_dir("uv").to_string_lossy()),
            EnvVar::new("UV_LINK_MODE", "clone"),
            EnvVar::new("UV_PROJECT_ENVIRONMENT", ".venv"),
        ]
    }
}
impl Lifecycle for Uv {
    fn warm_base(&self, ctx: &Ctx) -> Vec<Step> {
        vec![ctx.step("uv-sync", &["uv", "sync", "--frozen"])]
    }
    fn on_fork(&self, ctx: &Ctx) -> Vec<Step> {
        vec![ctx
            .step("uv-sync-offline", &["uv", "sync", "--frozen", "--offline"])
            .offline()]
    }
    fn health(&self, ctx: &Ctx) -> Vec<Step> {
        venv_health(ctx)
    }
}

// ---------------- pip + venv ----------------
pub struct Pip;
static PIP_META: FacetMeta = FacetMeta {
    id: "py.pip",
    layer: Layer::PackageManager,
    family: PY,
    platforms: Platforms::All,
    requires: &[],
};
impl Pip {
    fn req(ctx: &Ctx) -> String {
        ctx.detection
            .evidence
            .first()
            .cloned()
            .unwrap_or_else(|| "requirements.txt".into())
    }
    fn install(ctx: &Ctx, offline: bool) -> Vec<Step> {
        let wheels = ctx.shared_dir("pip-wheels").to_string_lossy().into_owned();
        let req = Self::req(ctx);
        let mut v = vec![ctx
            .step("venv", &["python3", "-m", "venv", ".venv"])
            .when(StepCond::IfMissing(".venv/bin/python".into()))];
        if !offline {
            v.push(ctx.step(
                "pip-download",
                &[".venv/bin/pip", "download", "-q", "-d", &wheels, "-r", &req],
            ));
        }
        v.push(
            ctx.step(
                "pip-install",
                &[
                    ".venv/bin/pip",
                    "install",
                    "-q",
                    "--no-index",
                    "--find-links",
                    &wheels,
                    "-r",
                    &req,
                ],
            )
            .offline(),
        );
        v
    }
}
impl Facet for Pip {
    fn meta(&self) -> &FacetMeta {
        &PIP_META
    }
    fn detect(&self, root: &Path) -> Option<Detection> {
        // Only when no stronger Python lockfile owns this root.
        if exists(root, "uv.lock") || exists(root, "poetry.lock") {
            return None;
        }
        first_existing(root, &["requirements.lock", "requirements.txt"]).map(|e| Detection {
            confidence: Confidence::Strong,
            evidence: vec![e],
        })
    }
    fn keys(&self) -> Option<&dyn KeyProvider> {
        Some(&LockfileKeys)
    }
    fn lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }
    fn paths(&self) -> Option<&dyn PathPolicy> {
        Some(&VenvPolicy)
    }
}
impl Lifecycle for Pip {
    fn warm_base(&self, ctx: &Ctx) -> Vec<Step> {
        Self::install(ctx, false)
    }
    fn on_fork(&self, ctx: &Ctx) -> Vec<Step> {
        Self::install(ctx, true)
    }
    fn health(&self, ctx: &Ctx) -> Vec<Step> {
        venv_health(ctx)
    }
}
