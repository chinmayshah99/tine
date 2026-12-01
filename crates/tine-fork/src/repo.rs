use crate::{io_at, ForkError, Result, Tine};
use std::path::{Path, PathBuf};
use tine_core::home::Store;
use tine_core::states::RepoState;
use tine_platform::LockMode;
use tine_state::RepoRow;

#[derive(Debug, Default, Clone)]
pub struct RepoOpts {
    /// Allow the store on a different volume than the repo (forces copy driver later).
    pub allow_cross_volume: bool,
}

fn slugify(p: &Path) -> String {
    let raw = p
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| "repo".into());
    let mut s: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    s = s.trim_matches('-').to_string();
    if s.is_empty() || !s.as_bytes()[0].is_ascii_alphabetic() {
        s = format!("r-{s}");
    }
    s.chars().take(30).collect()
}

impl Tine {
    /// Find the repo containing `dir` (also works from inside a fork via its manifest).
    pub fn repo_for(&self, dir: &Path) -> Result<RepoRow> {
        if let Ok(info) = self.whoami(dir) {
            return Ok(self.db()?.get_repo(&info.repo_id)?);
        }
        let top = tine_git::at(dir).toplevel()?;
        let top = top.canonicalize().map_err(io_at(&top))?;
        self.db()?
            .find_repo_by_path(&top.to_string_lossy())?
            .ok_or_else(|| ForkError::RepoNotRegistered(top.display().to_string()))
    }

    pub fn repo_by_key(&self, key: &str) -> Result<RepoRow> {
        self.db()?
            .find_repo(key)?
            .ok_or_else(|| ForkError::RepoNotRegistered(key.into()))
    }

    /// Register (idempotent). Record-then-act: row in Registering, then the store, then Active.
    pub fn repo_add(&self, dir: &Path, opts: &RepoOpts) -> Result<RepoRow> {
        let g = tine_git::at(dir);
        let top = g.toplevel()?;
        let top = top.canonicalize().map_err(io_at(&top))?;
        if tine_git::at(&top).is_linked_worktree()? {
            return Err(ForkError::LinkedWorktree);
        }
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        let path = top.to_string_lossy().into_owned();
        let mut db = self.db()?;
        if let Some(r) = db.find_repo_by_path(&path)? {
            if r.state == RepoState::Active {
                return Ok(r);
            }
            // A Registering row whose owner died: finish it below.
        }
        let common = tine_git::at(&top).common_dir()?;
        let root_commit = tine_git::at(&top).root_commit().unwrap_or_default();
        let mut slug = slugify(&top);
        let mut n = 2;
        while db.slug_taken(&slug)?
            && db
                .find_repo_by_path(&path)?
                .map(|r| r.slug != slug)
                .unwrap_or(true)
        {
            slug = format!("{}-{n}", slugify(&top));
            n += 1;
        }
        let row = match db.find_repo_by_path(&path)? {
            Some(r) => r,
            None => {
                // Store goes on the repo's volume so clones can be copy-on-write.
                let default = self.home.root().to_path_buf();
                let same = tine_files::same_volume(&default, &top).unwrap_or(false);
                let store: PathBuf = if same || opts.allow_cross_volume {
                    self.home.root().join("repos")
                } else {
                    top.parent().unwrap_or(&top).join(".tine-store")
                };
                let r =
                    db.insert_repo(&path, &common.to_string_lossy(), &root_commit, &slug, "")?;
                let store = store.join(&r.id);
                db.conn()
                    .execute(
                        "UPDATE repos SET store_path=?2 WHERE id=?1",
                        [&r.id, &store.to_string_lossy().into_owned()],
                    )
                    .map_err(tine_state::StateError::from)?;
                r
            }
        };
        let row = db.get_repo(&row.id)?;
        Store::new(&row.store_path)
            .ensure()
            .map_err(io_at(Path::new(&row.store_path)))?;
        db.set_repo_state(&row.id, RepoState::Registering, RepoState::Active)?;
        Ok(db.get_repo(&row.id)?)
    }

    pub fn repo_rm(&self, key: &str) -> Result<()> {
        let r = self.repo_by_key(key)?;
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        let _rl = self.lock(&self.home.repo_lock(&r.id), LockMode::Exclusive, "repo")?;
        self.db()?.delete_repo(&r.id)?;
        let store = Store::new(&r.store_path);
        for d in [store.bases(), store.forks(), store.trash()] {
            let _ = std::fs::remove_dir(&d);
        }
        let _ = std::fs::remove_dir(&r.store_path);
        Ok(())
    }

    pub(crate) fn store(&self, r: &RepoRow) -> Store {
        Store::new(&r.store_path)
    }
}
