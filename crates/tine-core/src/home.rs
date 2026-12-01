use std::path::{Path, PathBuf};

/// Layout of Tine's home directory (default `~/.tine`, overridable with `$TINE_HOME`).
#[derive(Debug, Clone)]
pub struct TineHome {
    root: PathBuf,
}

impl TineHome {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `$TINE_HOME` if set, else `~/.tine`.
    pub fn from_env() -> Self {
        if let Some(p) = std::env::var_os("TINE_HOME") {
            return Self::new(PathBuf::from(p));
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::new(home.join(".tine"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn db(&self) -> PathBuf {
        self.root.join("state.db")
    }
    pub fn config(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    pub fn ui_token(&self) -> PathBuf {
        self.root.join("ui.token")
    }
    pub fn locks(&self) -> PathBuf {
        self.root.join("locks")
    }
    pub fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }
    pub fn op_logs(&self) -> PathBuf {
        self.root.join("logs").join("ops")
    }
    pub fn op_log(&self, op_id: &str) -> PathBuf {
        self.op_logs().join(format!("{op_id}.log"))
    }
    pub fn shared(&self) -> PathBuf {
        self.root.join("shared")
    }
    pub fn default_store(&self, repo_id: &str) -> PathBuf {
        self.root.join("repos").join(repo_id)
    }

    pub fn gc_lock(&self) -> PathBuf {
        self.locks().join("gc.lock")
    }
    pub fn repo_lock(&self, repo_id: &str) -> PathBuf {
        self.locks().join(format!("repo-{repo_id}.lock"))
    }
    pub fn base_lock(&self, base_id: &str) -> PathBuf {
        self.locks().join(format!("base-{base_id}.lock"))
    }
    pub fn fork_lock(&self, repo_id: &str, name: &str) -> PathBuf {
        self.locks().join(format!("fork-{repo_id}-{name}.lock"))
    }
    pub fn op_lock(&self, op_id: &str) -> PathBuf {
        self.locks().join(format!("op-{op_id}.lock"))
    }

    /// Create the fixed directories.
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [
            self.root.clone(),
            self.locks(),
            self.tmp(),
            self.op_logs(),
            self.shared(),
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}

/// Paths inside a repo's store (`repos/<id>` or a same-volume store).
#[derive(Debug, Clone)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    pub fn bases(&self) -> PathBuf {
        self.root.join("bases")
    }
    pub fn forks(&self) -> PathBuf {
        self.root.join("forks")
    }
    pub fn trash(&self) -> PathBuf {
        self.root.join("trash")
    }
    pub fn base(&self, id: &str) -> PathBuf {
        self.bases().join(id)
    }
    pub fn base_partial(&self, id: &str) -> PathBuf {
        self.bases().join(format!(".{id}.partial"))
    }
    pub fn fork(&self, name: &str) -> PathBuf {
        self.forks().join(name)
    }
    pub fn fork_partial(&self, name: &str) -> PathBuf {
        self.forks().join(format!(".{name}.partial"))
    }
    pub fn trash_entry(&self, id: &str) -> PathBuf {
        self.trash().join(id)
    }
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [self.bases(), self.forks(), self.trash()] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}
