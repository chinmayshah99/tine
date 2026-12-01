//! Optional per-repo `tine.toml`.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

pub const CONFIG_FILE: &str = "tine.toml";
/// Folders skipped for one base (`tine base refresh --skip`), written into the base and
/// inherited by its forks. One repo-relative folder per line.
pub const SKIP_FILE: &str = ".tine/skip";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    #[serde(default)]
    pub tine_toml_version: Option<u32>,
    #[serde(default)]
    pub adapters: AdaptersConfig,
    #[serde(default)]
    pub fork: ForkConfig,
    #[serde(default)]
    pub base: BaseConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdaptersConfig {
    /// root ("." or a relative dir) -> facet ids to use there (overrides detection for those layers)
    #[serde(default)]
    pub pin: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub disable: Vec<String>,
    /// Extra directories (globs relative to the repo) never scanned for projects.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Directories scanned even though they match a default skip rule (e.g. "third_party/mylib").
    #[serde(default)]
    pub include: Vec<String>,
    /// Folders skipped by `--skip` or a base's `.tine/skip` (not read from tine.toml).
    #[serde(skip)]
    pub skipped: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkConfig {
    #[serde(default)]
    pub scrub: Vec<String>,
    /// Extra commands run after adapter on_fork steps, from the repo root.
    #[serde(default)]
    pub on_fork: Vec<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseConfig {
    /// "worktree" (default) or "pristine"
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub warm: Vec<Vec<String>>,
    /// Default for `tine base refresh --auto-skip`.
    #[serde(default)]
    pub auto_skip: Option<bool>,
}

impl RepoConfig {
    pub fn load(repo_root: &Path) -> Result<Self, String> {
        let p = repo_root.join(CONFIG_FILE);
        let mut cfg: Self = match std::fs::read_to_string(&p) {
            Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {e}", p.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(format!("{}: {e}", p.display())),
        };
        cfg.add_skips(&read_skip_file(repo_root));
        Ok(cfg)
    }

    /// Add folders to skip (normalised to `<dir>/**`), de-duplicated.
    pub fn add_skips(&mut self, dirs: &[String]) {
        for d in dirs {
            let g = format!("{}/**", normalize_dir(d));
            if !self.adapters.skipped.contains(&g) {
                self.adapters.skipped.push(g);
            }
        }
    }
}

pub fn normalize_dir(d: &str) -> String {
    d.trim()
        .trim_start_matches("./")
        .trim_end_matches("/**")
        .trim_end_matches('/')
        .to_string()
}

pub fn read_skip_file(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join(SKIP_FILE))
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Persist skips into the repo's tine.toml `[adapters] ignore`, keeping comments and layout.
pub fn save_skips(repo_root: &Path, dirs: &[String]) -> Result<Vec<String>, String> {
    let p = repo_root.join(CONFIG_FILE);
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut =
        text.parse().map_err(|e| format!("{}: {e}", p.display()))?;
    let adapters = doc
        .entry("adapters")
        .or_insert(toml_edit::table())
        .as_table_mut()
        .ok_or("[adapters] is not a table")?;
    let ignore = adapters
        .entry("ignore")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or("[adapters] ignore is not an array")?;
    let mut added = vec![];
    for d in dirs {
        let g = format!("{}/**", normalize_dir(d));
        if !ignore.iter().any(|v| v.as_str() == Some(&g)) {
            ignore.push(g.as_str());
            added.push(g);
        }
    }
    std::fs::write(&p, doc.to_string()).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(added)
}
