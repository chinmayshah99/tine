//! Resolution: find project roots, detect facets, collapse workspaces, resolve conflicts,
//! apply tine.toml, order by `requires`, compute the recipe hash.

use crate::config::RepoConfig;
use crate::facets::registry;
use crate::{Confidence, Ctx, Detection, Facet, Layer, Platforms};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tine_core::plan::{EnvVar, RelGlob, Step};

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("conflicting {layer:?} adapters at '{root}': {candidates:?}. Pin one in tine.toml: [adapters] pin = {{ \"{root}\" = [\"{first}\"] }}")]
    Conflict {
        layer: Layer,
        root: String,
        candidates: Vec<String>,
        first: String,
    },
    #[error("tine.toml pins unknown adapter '{0}'")]
    UnknownFacet(String),
    #[error("invalid tine.toml: {0}")]
    Config(String),
}

#[derive(Clone, Serialize)]
pub struct ResolvedFacet {
    pub id: &'static str,
    pub layer: Layer,
    pub family: &'static str,
    /// Root relative to the repo ("." for the top).
    pub root: String,
    pub detection: Detection,
    pub capabilities: Vec<&'static str>,
    /// Workspace this root belongs to, if it was collapsed into one.
    pub workspace_members: Vec<String>,
    #[serde(skip)]
    pub facet: &'static dyn Facet,
}

impl std::fmt::Debug for ResolvedFacet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.id, self.root)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Stack {
    pub facets: Vec<ResolvedFacet>,
    pub warnings: Vec<String>,
    /// Directories not scanned and why (vendored, submodule, nested repo, tine.toml ignore).
    pub skipped: Vec<(String, String)>,
    /// sha256 of facet ids, roots and evidence-file contents.
    pub recipe_hash: String,
    #[serde(skip)]
    pub extra_scrub: Vec<String>,
    #[serde(skip)]
    pub extra_on_fork: Vec<Vec<String>>,
    #[serde(skip)]
    pub extra_warm: Vec<Vec<String>>,
}

const MAX_DEPTH: usize = 4;

fn git_lines(repo: &Path, args: &[&str], stdin: Option<&str>) -> Option<Vec<String>> {
    use std::io::Write;
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if stdin.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    }
    let mut child = cmd.spawn().ok()?;
    if let Some(input) = stdin {
        child.stdin.take()?.write_all(input.as_bytes()).ok()?;
    }
    let out = child.wait_with_output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from)
            .collect()
    })
}

fn glob_hit(globs: &[String], r: &str) -> bool {
    globs.iter().any(|g| {
        let g = g.trim_end_matches('/');
        r == g.trim_end_matches("/**")
            || glob::Pattern::new(g).map(|p| p.matches(r)).unwrap_or(false)
            || r.starts_with(&format!("{}/", g.trim_end_matches("/**")))
    })
}

/// Candidate project roots, using git's own view of the repo (no hardcoded directory names):
/// - only directories that hold tracked or untracked-but-not-ignored files, so gitignored output
///   (node_modules, .venv, build dirs) is never scanned;
/// - submodules and nested repositories appear to git as single entries and are skipped;
/// - directories marked `linguist-vendored` / `linguist-generated` in .gitattributes are skipped;
/// - tine.toml `[adapters] ignore` / `include` override all of the above.
///
/// Returns (roots, skipped dirs with the reason).
fn candidate_roots(repo: &Path, cfg: &RepoConfig) -> (Vec<PathBuf>, Vec<(String, &'static str)>) {
    let Some(files) = git_lines(
        repo,
        &["ls-files", "--cached", "--others", "--exclude-standard"],
        None,
    ) else {
        // Not a git repo: only the top directory.
        return (vec![repo.to_path_buf()], vec![]);
    };
    let mut dirs = std::collections::BTreeSet::new();
    let mut skipped: Vec<(String, &'static str)> = vec![];
    for f in &files {
        let f = f.trim_end_matches('/');
        let p = repo.join(f);
        // A directory entry from ls-files is a submodule (gitlink) or a nested repo / untracked dir.
        if p.is_dir() {
            if p.join(".git").exists() {
                skipped.push((
                    f.to_string(),
                    if p.join(".git").is_file() {
                        "git submodule"
                    } else {
                        "nested git repository"
                    },
                ));
                continue;
            }
            dirs.insert(f.to_string()); // untracked directory collapsed by --directory
        }
        let mut cur = Path::new(f).parent();
        while let Some(d) = cur {
            let ds = d.to_string_lossy().to_string();
            if ds.is_empty() || d.components().count() > MAX_DEPTH {
                cur = d.parent();
                continue;
            }
            dirs.insert(ds);
            cur = d.parent();
        }
    }
    // Submodules listed in the index as gitlinks.
    if let Some(stage) = git_lines(repo, &["ls-files", "--stage"], None) {
        for l in stage.iter().filter(|l| l.starts_with("160000 ")) {
            if let Some(path) = l.split('\t').nth(1) {
                skipped.push((path.to_string(), "git submodule"));
                dirs.remove(path);
            }
        }
    }
    let skipped_paths: Vec<String> = skipped.iter().map(|(p, _)| p.clone()).collect();
    let dirs: Vec<String> = dirs
        .into_iter()
        .filter(|d| {
            !skipped_paths
                .iter()
                .any(|s| d == s || d.starts_with(&format!("{s}/")))
        })
        .collect();

    // .gitattributes vendored/generated, asked of git for a probe path inside each dir.
    let probe: String = dirs.iter().map(|d| format!("{d}/.tine-probe\n")).collect();
    let mut vendored = std::collections::BTreeSet::new();
    if !dirs.is_empty() {
        if let Some(attrs) = git_lines(
            repo,
            &[
                "check-attr",
                "--stdin",
                "linguist-vendored",
                "linguist-generated",
            ],
            Some(&probe),
        ) {
            for l in attrs {
                // "<path>: <attr>: <value>"
                let mut it = l.rsplitn(3, ": ");
                let (val, _attr, path) =
                    (it.next().unwrap_or(""), it.next(), it.next().unwrap_or(""));
                if matches!(val, "set" | "true") {
                    vendored.insert(path.trim_end_matches("/.tine-probe").to_string());
                }
            }
        }
    }

    let mut out = vec![repo.to_path_buf()];
    for d in dirs {
        let forced = cfg
            .adapters
            .include
            .iter()
            .any(|g| glob_hit(std::slice::from_ref(g), &d) || g.starts_with(&format!("{d}/")));
        let reason = if glob_hit(&cfg.adapters.skipped, &d) {
            Some("skipped for this base (--skip)")
        } else if glob_hit(&cfg.adapters.ignore, &d) {
            Some("ignored in tine.toml")
        } else if !forced && vendored.contains(&d) {
            Some("marked vendored/generated in .gitattributes")
        } else {
            None
        };
        match reason {
            Some(r) => {
                // report only the top-most skipped dir of each subtree
                if !skipped.iter().any(|(p, _)| d.starts_with(&format!("{p}/"))) {
                    skipped.push((d, r));
                }
            }
            None if !skipped.iter().any(|(p, _)| d.starts_with(&format!("{p}/"))) => {
                out.push(repo.join(d))
            }
            None => {}
        }
    }
    skipped.sort();
    skipped.dedup_by(|a, b| a.0 == b.0);
    (out, skipped)
}

fn rel(repo: &Path, p: &Path) -> String {
    let r = p.strip_prefix(repo).unwrap_or(p);
    if r.as_os_str().is_empty() {
        ".".into()
    } else {
        r.to_string_lossy().into_owned()
    }
}

fn depth(root: &str) -> usize {
    if root == "." {
        0
    } else {
        root.matches('/').count() + 1
    }
}

fn platform_ok(p: Platforms) -> bool {
    match p {
        Platforms::All => true,
        Platforms::MacOnly => cfg!(target_os = "macos"),
    }
}

pub fn resolve(repo: &Path) -> Result<Stack, AdapterError> {
    resolve_with(repo, registry())
}

/// Resolve while skipping extra folders (e.g. `tine base refresh --skip`).
pub fn resolve_skipping(repo: &Path, skip: &[String]) -> Result<Stack, AdapterError> {
    resolve_inner(repo, registry(), skip)
}

pub fn resolve_with(repo: &Path, reg: &[&'static dyn Facet]) -> Result<Stack, AdapterError> {
    resolve_inner(repo, reg, &[])
}

fn resolve_inner(
    repo: &Path,
    reg: &[&'static dyn Facet],
    skip: &[String],
) -> Result<Stack, AdapterError> {
    let mut cfg = RepoConfig::load(repo).map_err(AdapterError::Config)?;
    for d in skip {
        let n = crate::config::normalize_dir(d);
        if n.is_empty() || n == "." || !repo.join(&n).is_dir() {
            return Err(AdapterError::Config(format!(
                "--skip {d}: no such folder in the repo"
            )));
        }
    }
    cfg.add_skips(skip);
    let mut warnings = vec![];
    for id in cfg
        .adapters
        .pin
        .values()
        .flatten()
        .chain(cfg.adapters.disable.iter())
    {
        if !reg.iter().any(|f| f.meta().id == id) {
            return Err(AdapterError::UnknownFacet(id.clone()));
        }
    }

    // 1+2. detect at every candidate root
    let mut found: Vec<ResolvedFacet> = vec![];
    let (roots, skipped) = candidate_roots(repo, &cfg);
    for root in roots {
        let r = rel(repo, &root);
        for f in reg.iter().copied() {
            if !platform_ok(f.meta().platforms)
                || cfg.adapters.disable.iter().any(|d| d == f.meta().id)
            {
                continue;
            }
            if let Some(det) = f.detect(&root) {
                found.push(ResolvedFacet {
                    id: f.meta().id,
                    layer: f.meta().layer,
                    family: f.meta().family.0,
                    root: r.clone(),
                    detection: det,
                    capabilities: crate::capability_names(f),
                    workspace_members: vec![],
                    facet: f,
                });
            }
        }
    }

    // 3. workspace collapse: members of a workspace drop their own same-family package managers
    //    (and toolchains), which the workspace root owns.
    let mut owned: BTreeMap<(String, &'static str), String> = BTreeMap::new(); // (member root, family) -> workspace root
    for f in found.iter_mut() {
        if let Some(ws) = f.facet.workspace() {
            let base = if f.root == "." {
                repo.to_path_buf()
            } else {
                repo.join(&f.root)
            };
            let members: Vec<String> = ws
                .members(&base)
                .into_iter()
                .map(|m| rel(repo, &base.join(m)))
                .collect();
            for m in &members {
                owned.insert((m.clone(), f.family), f.root.clone());
            }
            f.workspace_members = members;
        }
    }
    found.retain(|f| {
        let collapsed = matches!(f.layer, Layer::PackageManager | Layer::Toolchain)
            && owned.contains_key(&(f.root.clone(), f.family));
        !collapsed
    });

    // 6 (early). pins: at a pinned root, keep only pinned facets for the layers they cover.
    for (root, ids) in &cfg.adapters.pin {
        let pinned_layers: BTreeSet<Layer> = ids
            .iter()
            .filter_map(|id| {
                reg.iter()
                    .find(|f| f.meta().id == id)
                    .map(|f| f.meta().layer)
            })
            .collect();
        found.retain(|f| {
            f.root != *root || !pinned_layers.contains(&f.layer) || ids.iter().any(|i| i == f.id)
        });
    }

    // 4. one facet per (root, layer, family); conflicts at Strong+ are errors.
    let mut groups: BTreeMap<(String, Layer, &'static str), Vec<usize>> = BTreeMap::new();
    for (i, f) in found.iter().enumerate() {
        groups
            .entry((f.root.clone(), f.layer, f.family))
            .or_default()
            .push(i);
    }
    let mut keep = BTreeSet::new();
    for ((root, layer, _), idxs) in groups {
        let best = idxs
            .iter()
            .map(|i| found[*i].detection.confidence)
            .max()
            .unwrap();
        let top: Vec<usize> = idxs
            .iter()
            .copied()
            .filter(|i| found[*i].detection.confidence == best)
            .collect();
        if top.len() > 1 && best >= Confidence::Strong {
            let candidates: Vec<String> = top.iter().map(|i| found[*i].id.to_string()).collect();
            return Err(AdapterError::Conflict {
                layer,
                root,
                first: candidates[0].clone(),
                candidates,
            });
        }
        keep.insert(top[0]);
    }
    let mut facets: Vec<ResolvedFacet> = found
        .into_iter()
        .enumerate()
        .filter(|(i, _)| keep.contains(i))
        .map(|(_, f)| f)
        .collect();

    // 5. requires: same root or an ancestor root (workspace) must provide it.
    let snapshot = facets.clone();
    facets.retain(|f| {
        let ok = f.facet.meta().requires.iter().all(|req| {
            snapshot.iter().any(|o| {
                o.layer == req.layer
                    && o.family == req.family.0
                    && (o.root == f.root
                        || o.root == "."
                        || f.root.starts_with(&format!("{}/", o.root))
                        || o.workspace_members.contains(&f.root))
            })
        });
        if !ok {
            warnings.push(format!(
                "{} at '{}' dropped: required adapter missing",
                f.id, f.root
            ));
        }
        ok
    });

    // 7. order: topological on `requires` (layer edges), tie-break by layer, depth, root, id.
    facets.sort_by(|a, b| {
        (a.layer, depth(&a.root), &a.root, a.id).cmp(&(b.layer, depth(&b.root), &b.root, b.id))
    });
    let facets = topo(facets);

    // 8. recipe hash: ids, roots and the bytes of each evidence file.
    let mut h = String::new();
    for f in &facets {
        h.push_str(&format!("{}@{}\n", f.id, f.root));
        for e in &f.detection.evidence {
            let p = repo.join(&f.root).join(e);
            let bytes = std::fs::read(&p).unwrap_or_default();
            h.push_str(&format!("  {e}:{}\n", tine_core::sha256_hex(&bytes)));
        }
    }
    for g in cfg
        .adapters
        .ignore
        .iter()
        .chain(cfg.adapters.skipped.iter())
    {
        h.push_str(&format!("ignore:{g}\n"));
    }
    for c in cfg.base.warm.iter().chain(cfg.fork.on_fork.iter()) {
        h.push_str(&format!("cmd:{c:?}\n"));
    }
    Ok(Stack {
        facets,
        warnings,
        skipped: skipped
            .into_iter()
            .map(|(p, w)| (p, w.to_string()))
            .collect(),
        recipe_hash: tine_core::sha256_hex(h.as_bytes())[..16].to_string(),
        extra_scrub: cfg.fork.scrub,
        extra_on_fork: cfg.fork.on_fork,
        extra_warm: cfg.base.warm,
    })
}

/// Kahn's algorithm over `requires` edges, stable with respect to the incoming order.
fn topo(facets: Vec<ResolvedFacet>) -> Vec<ResolvedFacet> {
    let n = facets.len();
    let deps: Vec<Vec<usize>> = facets
        .iter()
        .map(|f| {
            (0..n)
                .filter(|j| {
                    f.facet
                        .meta()
                        .requires
                        .iter()
                        .any(|r| facets[*j].layer == r.layer && facets[*j].family == r.family.0)
                })
                .collect()
        })
        .collect();
    let mut done = vec![false; n];
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let next = (0..n).find(|i| !done[*i] && deps[*i].iter().all(|d| done[*d] || *d == *i));
        let i = next.unwrap_or_else(|| (0..n).find(|i| !done[*i]).unwrap()); // cycle: fall back to order
        done[i] = true;
        out.push(facets[i].clone());
    }
    out
}

/// The executable plan for a tree (base or fork), derived from a stack.
pub struct TreePlan {
    pub env: Vec<EnvVar>,
    pub steps: Vec<Step>,
    pub scrub: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    WarmBase,
    OnFork,
    Health,
}

impl Stack {
    pub fn plan(&self, tree: &Path, shared: &Path, phase: Phase) -> TreePlan {
        let mut env = vec![];
        let mut steps = vec![];
        let mut scrub = vec![];
        for f in &self.facets {
            let root = if f.root == "." {
                tree.to_path_buf()
            } else {
                tree.join(&f.root)
            };
            let ctx = Ctx {
                root: &root,
                tree,
                shared,
                detection: &f.detection,
            };
            if let Some(e) = f.facet.env() {
                env.extend(e.env(&ctx));
            }
            if let Some(p) = f.facet.paths() {
                scrub.extend(p.fork_scrub(&ctx).into_iter().map(|RelGlob(g)| {
                    if f.root == "." {
                        g
                    } else {
                        format!("{}/{g}", f.root)
                    }
                }));
            }
            if let Some(l) = f.facet.lifecycle() {
                let s = match phase {
                    Phase::WarmBase => l.warm_base(&ctx),
                    Phase::OnFork => l.on_fork(&ctx),
                    Phase::Health => l.health(&ctx),
                };
                steps.extend(s.into_iter().map(|mut s| {
                    s.id = format!("{}:{}", f.id, s.id);
                    s
                }));
            }
        }
        scrub.extend(self.extra_scrub.iter().cloned());
        let extra = match phase {
            Phase::WarmBase => &self.extra_warm,
            Phase::OnFork => &self.extra_on_fork,
            Phase::Health => &vec![],
        };
        for (i, argv) in extra.iter().enumerate() {
            let a: Vec<&str> = argv.iter().map(String::as_str).collect();
            if !a.is_empty() {
                steps.push(Step::new(format!("tine.toml:{i}"), &a));
            }
        }
        TreePlan { env, steps, scrub }
    }
}

#[cfg(test)]
mod tests;

fn on_path(tool: &str) -> bool {
    if tool.contains('/') {
        return true; // relative/absolute paths (e.g. .venv/bin/pip) exist only after earlier steps
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
        .unwrap_or(false)
}

impl Stack {
    /// Checks run before any cloning: every step's program is on PATH, and each facet's own checks.
    pub fn preflight(&self, tree: &Path, shared: &Path, phase: Phase) -> Vec<crate::Problem> {
        let mut out = vec![];
        for f in &self.facets {
            let root = if f.root == "." {
                tree.to_path_buf()
            } else {
                tree.join(&f.root)
            };
            let ctx = Ctx {
                root: &root,
                tree,
                shared,
                detection: &f.detection,
            };
            if let Some(l) = f.facet.lifecycle() {
                let steps = match phase {
                    Phase::WarmBase => l.warm_base(&ctx),
                    Phase::OnFork => l.on_fork(&ctx),
                    Phase::Health => l.health(&ctx),
                };
                let mut seen = std::collections::BTreeSet::new();
                for s in steps {
                    let tool = s.argv[0].clone();
                    if seen.insert(tool.clone()) && !on_path(&tool) {
                        out.push(crate::Problem {
                            facet: f.id.into(),
                            root: f.root.clone(),
                            message: format!("`{tool}` is not installed or not on PATH"),
                            fix: format!("install {tool}, or skip this project: tine base refresh --skip {} (--save to remember, or --auto-skip for all such projects)", f.root),
                        });
                    }
                }
            }
            if let Some(p) = f.facet.preflight() {
                for m in p.check(&ctx) {
                    out.push(crate::Problem {
                        facet: f.id.into(),
                        root: f.root.clone(),
                        message: m,
                        fix: format!("upgrade the tool, or skip this project: tine base refresh --skip {} (--save to remember, or --auto-skip for all such projects)", f.root),
                    });
                }
            }
        }
        out
    }
}
