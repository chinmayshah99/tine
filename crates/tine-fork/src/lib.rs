//! Orchestration: repos, bases, forks, reconcile and gc.
//!
//! Rules (see the design): record before act; every change is a CAS transition; ownership is
//! decided by file locks, never PIDs; lock order gc -> repo -> base(s by id) -> fork.

mod base;
mod fork;
mod reconcile;
mod repo;

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tine_core::states::OpState;
use tine_core::TineHome;
use tine_platform::{LockGuard, LockMode};
use tine_state::Db;

pub use base::{BaseOpts, BaseOutcome, SkipNote};
pub use fork::{ForkInfo, NewOpts, NewOutcome};
pub use reconcile::{GcReport, Issue};
pub use repo::RepoOpts;

#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    #[error(transparent)]
    State(#[from] tine_state::StateError),
    #[error(transparent)]
    Files(#[from] tine_files::FilesError),
    #[error(transparent)]
    Git(#[from] tine_git::GitError),
    #[error(transparent)]
    Exec(#[from] tine_exec::ExecError),
    #[error(transparent)]
    Adapter(#[from] tine_adapters::AdapterError),
    #[error("step {step} failed in {root}:\n{detail}\nhint: {hint}")]
    Step {
        step: String,
        root: String,
        /// The project folder, repo-relative ("." = repo root).
        dir: String,
        detail: String,
        hint: String,
    },
    #[error("{} problem(s) found before starting:{}", .0.len(), .0.iter().map(|p| format!("\n  - {} ({} at '{}')\n    fix: {}", p.message, p.facet, p.root, p.fix)).collect::<String>())]
    Preflight(Vec<tine_adapters::Problem>),
    #[error(transparent)]
    Name(#[from] tine_core::NameError),
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "{0} is not registered with tine (run `tine repo add` or `tine base refresh` inside it)"
    )]
    RepoNotRegistered(String),
    #[error("linked git worktrees and submodules are not supported yet; run tine from the main checkout")]
    LinkedWorktree,
    #[error("no ready base for this repo; run `tine base refresh` first")]
    NoBase,
    #[error("base {0} not found")]
    BaseNotFound(String),
    #[error("fork '{0}' already exists")]
    NameTaken(String),
    #[error("fork '{0}' not found")]
    ForkNotFound(String),
    #[error("{what} is busy (another tine process holds {lock})")]
    Busy { what: String, lock: String },
    #[error("not enough free disk: need {need_gb:.1} GB free, have {free_gb:.1} GB (set TINE_MIN_FREE_GB to change the floor)")]
    InsufficientSpace { need_gb: f64, free_gb: f64 },
    #[error("not inside a tine fork (no .tine/fork.json found above {0})")]
    NotAFork(PathBuf),
    #[error("fork '{name}' is {state}; {hint}")]
    WrongState {
        name: String,
        state: String,
        hint: String,
    },
}

pub type Result<T> = std::result::Result<T, ForkError>;

impl ForkError {
    /// Project folders this error could be skipped around (None = not skippable, e.g. repo root).
    pub fn skippable_projects(&self) -> Option<Vec<(String, String)>> {
        match self {
            ForkError::Preflight(ps) if ps.iter().all(|p| p.root != ".") => {
                let mut v: Vec<(String, String)> = vec![];
                for p in ps {
                    if !v.iter().any(|(r, _)| *r == p.root) {
                        v.push((p.root.clone(), p.message.clone()));
                    }
                }
                Some(v)
            }
            ForkError::Step {
                dir, step, detail, ..
            } if dir != "." => Some(vec![(
                dir.clone(),
                format!("{step}: {}", detail.lines().next().unwrap_or("")),
            )]),
            _ => None,
        }
    }
}

pub(crate) fn io_at(path: &Path) -> impl FnOnce(std::io::Error) -> ForkError + '_ {
    move |source| ForkError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Entry point. Cheap to create; opens a fresh DB connection per call site.
#[derive(Clone)]
pub struct Tine {
    pub home: TineHome,
    pub lock_timeout: Duration,
}

impl Tine {
    pub fn new(home: TineHome) -> Result<Self> {
        home.ensure().map_err(io_at(home.root()))?;
        Ok(Self {
            home,
            lock_timeout: Duration::from_secs(30),
        })
    }

    pub fn db(&self) -> Result<Db> {
        Ok(Db::open(&self.home.db())?)
    }

    pub(crate) fn lock(&self, p: &Path, mode: LockMode, what: &str) -> Result<LockGuard> {
        tine_platform::lock(p, mode, self.lock_timeout).map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut {
                ForkError::Busy {
                    what: what.into(),
                    lock: p.display().to_string(),
                }
            } else {
                ForkError::Io {
                    path: p.into(),
                    source: e,
                }
            }
        })
    }

    pub(crate) fn try_lock(&self, p: &Path, mode: LockMode) -> Result<Option<LockGuard>> {
        tine_platform::try_lock(p, mode).map_err(io_at(p))
    }

    /// Start an operation: a row in `ops` plus an op lock held for its lifetime.
    pub(crate) fn begin_op(&self, kind: &str, target: &str, id: Option<&str>) -> Result<Op> {
        let id = id.map(str::to_string).unwrap_or_else(tine_core::new_id);
        let lock = self.lock(&self.home.op_lock(&id), LockMode::Exclusive, "op")?;
        let log = self.home.op_log(&id);
        self.db()?
            .insert_op(&id, kind, target, &log.to_string_lossy())?;
        Ok(Op {
            id,
            log,
            _lock: lock,
            home: self.home.clone(),
            done: false,
        })
    }

    /// Minimum free bytes to keep on the store volume.
    pub(crate) fn min_free_bytes(&self) -> u64 {
        let gb: f64 = std::env::var("TINE_MIN_FREE_GB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5.0);
        (gb * 1e9) as u64
    }
}

pub(crate) struct Op {
    pub id: String,
    pub log: PathBuf,
    _lock: LockGuard,
    home: TineHome,
    done: bool,
}

impl Op {
    pub fn finish<T>(mut self, r: &Result<T>) {
        self.done = true;
        if let Ok(mut db) = Db::open(&self.home.db()) {
            let _ = match r {
                Ok(_) => db.finish_op(&self.id, OpState::Succeeded, None),
                Err(e) => db.finish_op(&self.id, OpState::Failed, Some(&e.to_string())),
            };
        }
        let _ = std::fs::remove_file(self.home.op_lock(&self.id));
    }
}

impl Drop for Op {
    fn drop(&mut self) {
        if !self.done {
            if let Ok(mut db) = Db::open(&self.home.db()) {
                let _ = db.finish_op(&self.id, OpState::Cancelled, Some("dropped"));
            }
        }
    }
}

/// Debug-only crash injection: `TINE_FAILPOINT=<name>` aborts the process at that point.
/// Abort (not exit) so no destructors run, like a real crash or SIGKILL.
pub fn failpoint(name: &str) {
    #[cfg(any(debug_assertions, feature = "failpoints"))]
    if std::env::var("TINE_FAILPOINT").as_deref() == Ok(name) {
        eprintln!("tine: failpoint {name} hit, aborting");
        std::process::abort();
    }
    #[cfg(not(any(debug_assertions, feature = "failpoints")))]
    let _ = name;
}

/// Every failpoint name, for the crash-matrix test.
pub const FAILPOINTS: &[&str] = &[
    "fork.pending",
    "fork.cloning",
    "fork.after_clone",
    "fork.branching.before_rename",
    "fork.branching.after_rename",
    "fork.scrubbing",
    "fork.hooking",
    "fork.rm.after_db_before_rename",
    "fork.rm.after_rename",
    "base.cloning",
    "base.preparing",
    "base.warming",
    "base.sealing.before_rename",
    "base.sealing.after_rename",
];

/// Manifest written into each base/fork (`.tine/*.json`), mirroring the DB row.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct Manifest {
    pub kind: String,
    pub id: String,
    pub repo_id: String,
    pub repo_path: String,
    pub name: Option<String>,
    pub base_id: Option<String>,
    pub commit: String,
    pub branch: Option<String>,
    pub tine_version: String,
}

pub(crate) fn write_manifest(tree: &Path, file: &str, m: &Manifest) -> Result<()> {
    let dir = tree.join(".tine");
    std::fs::create_dir_all(&dir).map_err(io_at(&dir))?;
    let p = dir.join(file);
    let tmp = dir.join(format!(".{file}.tmp"));
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(m).expect("manifest serializes"),
    )
    .map_err(io_at(&tmp))?;
    std::fs::rename(&tmp, &p).map_err(io_at(&p))?;
    Ok(())
}

/// Delete each glob (relative to `tree`). Missing paths are fine.
pub(crate) fn scrub(tree: &Path, globs: &[String]) -> Result<()> {
    for g in globs {
        let pat = tree.join(g).to_string_lossy().into_owned();
        for p in glob::glob(&pat).into_iter().flatten().flatten() {
            if !p.starts_with(tree) {
                continue;
            }
            let r = if p.is_dir() && !p.is_symlink() {
                std::fs::remove_dir_all(&p)
            } else {
                std::fs::remove_file(&p)
            };
            match r {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(ForkError::Io { path: p, source: e }),
            }
        }
    }
    Ok(())
}

/// `remove_dir_all` that treats NotFound as success.
pub(crate) fn remove_tree(p: &Path) -> Result<()> {
    match std::fs::remove_dir_all(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ForkError::Io {
            path: p.into(),
            source: e,
        }),
    }
}
