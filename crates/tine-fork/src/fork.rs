use crate::{
    failpoint, io_at, remove_tree, scrub, write_manifest, ForkError, Manifest, Result, Tine,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tine_adapters::resolve::Phase;
use tine_core::states::{BaseState, ForkDetail, ForkState};
use tine_core::ForkName;
use tine_platform::LockMode;
use tine_state::{BaseRow, ForkRow, RepoRow};

#[derive(Debug, Default, Clone)]
pub struct NewOpts {
    pub base: Option<String>,
    pub no_hooks: bool,
    pub allow_copy: bool,
    /// Pre-chosen operation id, so a caller (the UI) can report it before the work starts.
    pub op_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Timings {
    pub clone_ms: u128,
    pub git_ms: u128,
    pub scrub_ms: u128,
    pub hooks_ms: u128,
    pub total_ms: u128,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewOutcome {
    pub fork: ForkRow,
    pub timings: Timings,
}

/// What `tine whoami` reports, read from `.tine/fork.json`.
#[derive(Debug, Clone, Serialize)]
pub struct ForkInfo {
    pub name: String,
    pub fork_id: String,
    pub repo_id: String,
    pub repo_path: String,
    pub base_id: String,
    pub commit: String,
    pub branch: String,
    pub path: PathBuf,
}

impl Tine {
    pub fn fork_new(&self, repo: &RepoRow, name: &str, opts: &NewOpts) -> Result<NewOutcome> {
        let t0 = Instant::now();
        let name = ForkName::parse(name)?;
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        let _rl = self.lock(&self.home.repo_lock(&repo.id), LockMode::Shared, "repo")?;
        let base = self.pick_base(repo, opts.base.as_deref())?;
        let _bl = self.lock(&self.home.base_lock(&base.id), LockMode::Shared, "base")?;
        let _fl = self.lock(
            &self.home.fork_lock(&repo.id, name.as_str()),
            LockMode::Exclusive,
            "fork",
        )?;

        let mut db = self.db()?;
        // Re-check the base under its lock (it may have been retired meanwhile).
        let base = db.get_base(&base.id)?;
        if base.state != BaseState::Ready {
            return Err(ForkError::NoBase);
        }
        let store = self.store(repo);
        let driver = match base
            .driver
            .as_deref()
            .and_then(tine_files::DriverKind::parse)
        {
            Some(k) if k.is_cow() || opts.allow_copy => tine_files::driver_for(k),
            _ => tine_files::select_driver(&store.root, opts.allow_copy)?,
        };
        let free =
            tine_platform::DiskInfo::free_bytes(tine_platform::Platform::current(), &store.root)
                .unwrap_or(u64::MAX);
        let need = self.min_free_bytes()
            + if driver.kind().is_cow() {
                0
            } else {
                tine_files::tree_size(Path::new(&base.path))
            };
        if free < need {
            return Err(ForkError::InsufficientSpace {
                need_gb: need as f64 / 1e9,
                free_gb: free as f64 / 1e9,
            });
        }

        if !opts.no_hooks {
            let stack = tine_adapters::resolve(Path::new(&base.path))?;
            let problems =
                stack.preflight(Path::new(&base.path), &self.home.shared(), Phase::OnFork);
            if !problems.is_empty() {
                return Err(ForkError::Preflight(problems));
            }
        }
        let op = self.begin_op("fork.new", name.as_str(), opts.op_id.as_deref())?;
        let final_ = store.fork(name.as_str());
        let partial = store.fork_partial(name.as_str());
        let row = match db.find_fork(&repo.id, name.as_str())? {
            Some(f) if f.state == ForkState::Failed => {
                remove_tree(&partial)?;
                db.reclaim_failed_fork(&f.id, &base.id, driver.kind().as_str(), &op.id)?;
                db.get_fork(&f.id)?
            }
            Some(_) => {
                let r: Result<()> = Err(ForkError::NameTaken(name.to_string()));
                op.finish(&r);
                return Err(ForkError::NameTaken(name.to_string()));
            }
            None => db.insert_fork(
                &repo.id,
                name.as_str(),
                &base.id,
                &final_.to_string_lossy(),
                &name.branch(),
                driver.kind().as_str(),
                &op.id,
            )?,
        };
        if final_.exists() {
            // An orphan folder with no row: move it aside rather than clobber or fail.
            let t = store.trash_entry(&tine_core::new_id());
            std::fs::rename(&final_, &t).map_err(io_at(&final_))?;
        }
        failpoint("fork.pending");

        let r = self.build_fork(
            repo,
            &base,
            &row,
            &name,
            driver.as_ref(),
            &partial,
            &final_,
            &op.log,
            opts,
            t0,
        );
        if let Err(e) = &r {
            let mut db = self.db()?;
            if let Ok(cur) = db.get_fork(&row.id) {
                let (to, det) = if final_.exists() {
                    (ForkState::Broken, ForkDetail::HooksFailed)
                } else {
                    (ForkState::Failed, ForkDetail::Interrupted)
                };
                if cur.state.next_allowed().contains(&to) && cur.state != to {
                    let _ = db.transition_fork(&row.id, cur.state, to, det, Some(&e.to_string()));
                } else if cur.state.next_allowed().contains(&ForkState::Broken) {
                    let _ = db.transition_fork(
                        &row.id,
                        cur.state,
                        ForkState::Broken,
                        ForkDetail::FolderDamaged,
                        Some(&e.to_string()),
                    );
                }
            }
            let _ = remove_tree(&partial);
        }
        op.finish(&r);
        r
    }

    fn pick_base(&self, repo: &RepoRow, key: Option<&str>) -> Result<BaseRow> {
        let db = self.db()?;
        match key {
            Some(k) => {
                let b = db
                    .find_base(k)?
                    .ok_or_else(|| ForkError::BaseNotFound(k.into()))?;
                if b.repo_id != repo.id || b.state != BaseState::Ready {
                    return Err(ForkError::BaseNotFound(k.into()));
                }
                Ok(b)
            }
            None => db.newest_ready_base(&repo.id)?.ok_or(ForkError::NoBase),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_fork(
        &self,
        repo: &RepoRow,
        base: &BaseRow,
        row: &ForkRow,
        name: &ForkName,
        driver: &dyn tine_files::Driver,
        partial: &Path,
        final_: &Path,
        log: &Path,
        opts: &NewOpts,
        t0: Instant,
    ) -> Result<NewOutcome> {
        let mut db = self.db()?;
        let id = &row.id;

        db.transition_fork(
            id,
            ForkState::Pending,
            ForkState::Cloning,
            ForkDetail::None,
            None,
        )?;
        failpoint("fork.cloning");
        let t = Instant::now();
        driver.materialize(Path::new(&base.path), partial)?;
        let clone_ms = t.elapsed().as_millis();
        failpoint("fork.after_clone");

        db.transition_fork(
            id,
            ForkState::Cloning,
            ForkState::Branching,
            ForkDetail::None,
            None,
        )?;
        failpoint("fork.branching.before_rename");
        std::fs::rename(partial, final_).map_err(io_at(final_))?;
        failpoint("fork.branching.after_rename");
        let t = Instant::now();
        self.branch_fork(repo, base, id, name, final_)?;
        let git_ms = t.elapsed().as_millis();

        db.transition_fork(
            id,
            ForkState::Branching,
            ForkState::Scrubbing,
            ForkDetail::None,
            None,
        )?;
        failpoint("fork.scrubbing");
        let t = Instant::now();
        let stack = tine_adapters::resolve(final_)?;
        let plan = stack.plan(final_, &self.home.shared(), Phase::OnFork);
        self.scrub_fork(final_, &plan.scrub)?;
        let scrub_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let detail = if opts.no_hooks {
            db.transition_fork(
                id,
                ForkState::Scrubbing,
                ForkState::Ready,
                ForkDetail::HooksSkipped,
                None,
            )?;
            ForkDetail::HooksSkipped
        } else {
            db.transition_fork(
                id,
                ForkState::Scrubbing,
                ForkState::Hooking,
                ForkDetail::None,
                None,
            )?;
            failpoint("fork.hooking");
            if let Err(e) = self.run_steps(final_, &plan.env, &plan.steps, log) {
                db.transition_fork(
                    id,
                    ForkState::Hooking,
                    ForkState::Broken,
                    ForkDetail::HooksFailed,
                    Some(&e.to_string()),
                )?;
                return Err(e);
            }
            db.transition_fork(
                id,
                ForkState::Hooking,
                ForkState::Ready,
                ForkDetail::HooksOk,
                None,
            )?;
            ForkDetail::HooksOk
        };
        let _ = detail;
        let timings = Timings {
            clone_ms,
            git_ms,
            scrub_ms,
            hooks_ms: t.elapsed().as_millis(),
            total_ms: t0.elapsed().as_millis(),
        };
        db.set_fork_timings(id, &serde_json::to_string(&timings).unwrap_or_default())?;
        Ok(NewOutcome {
            fork: db.get_fork(id)?,
            timings,
        })
    }

    /// Idempotent: safe to re-run during recovery.
    pub(crate) fn branch_fork(
        &self,
        repo: &RepoRow,
        base: &BaseRow,
        fork_id: &str,
        name: &ForkName,
        dir: &Path,
    ) -> Result<()> {
        let g = tine_git::at(dir);
        g.run(&[
            "checkout",
            "--quiet",
            "-B",
            &name.branch(),
            &base.commit_sha,
        ])?;
        g.run(&["update-index", "-q", "--refresh"]).ok();
        let _ = std::fs::remove_file(dir.join(".tine/base.json"));
        write_manifest(
            dir,
            "fork.json",
            &Manifest {
                kind: "fork".into(),
                id: fork_id.into(),
                repo_id: repo.id.clone(),
                repo_path: repo.path.clone(),
                name: Some(name.to_string()),
                base_id: Some(base.id.clone()),
                commit: base.commit_sha.clone(),
                branch: Some(name.branch()),
                tine_version: env!("CARGO_PKG_VERSION").into(),
            },
        )?;
        let exclude = dir.join(".git/info/exclude");
        let cur = std::fs::read_to_string(&exclude).unwrap_or_default();
        if !cur.lines().any(|l| l.trim() == "/.tine/") {
            if let Some(p) = exclude.parent() {
                std::fs::create_dir_all(p).map_err(io_at(p))?;
            }
            std::fs::write(
                &exclude,
                format!(
                    "{cur}{}/.tine/\n",
                    if cur.is_empty() || cur.ends_with('\n') {
                        ""
                    } else {
                        "\n"
                    }
                ),
            )
            .map_err(io_at(&exclude))?;
        }
        Ok(())
    }

    /// Only git lock files plus adapter/tine.toml declared paths; never a tree-wide `*.lock`.
    pub(crate) fn scrub_fork(&self, dir: &Path, globs: &[String]) -> Result<()> {
        let mut all = vec![
            ".git/*.lock".to_string(),
            ".git/refs/heads/**/*.lock".to_string(),
            ".tine/tmp".to_string(),
        ];
        all.extend(globs.iter().cloned());
        scrub(dir, &all)
    }

    /// Re-run scrub + on_fork hooks: Ready/Broken -> Scrubbing -> Hooking -> Ready.
    pub fn fork_repair(&self, repo: &RepoRow, name: &str) -> Result<ForkRow> {
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        let _fl = self.lock(
            &self.home.fork_lock(&repo.id, name),
            LockMode::Exclusive,
            "fork",
        )?;
        let mut db = self.db()?;
        let f = db
            .find_fork(&repo.id, name)?
            .ok_or_else(|| ForkError::ForkNotFound(name.into()))?;
        let dir = PathBuf::from(&f.path);
        if !matches!(f.state, ForkState::Ready | ForkState::Broken) || !dir.exists() {
            return Err(ForkError::WrongState {
                name: name.into(),
                state: format!("{}/{}", f.state, f.detail),
                hint: "remove it with `tine rm` and create a new one".into(),
            });
        }
        let op = self.begin_op("fork.repair", name, None)?;
        let r = (|| -> Result<ForkRow> {
            let base = db.get_base(&f.base_id)?;
            let fname = ForkName::parse(name)?;
            db.transition_fork(&f.id, f.state, ForkState::Scrubbing, ForkDetail::None, None)?;
            if tine_git::at(&dir).current_branch()?.is_none() {
                self.branch_fork(repo, &base, &f.id, &fname, &dir)?;
            }
            let stack = tine_adapters::resolve(&dir)?;
            let plan = stack.plan(&dir, &self.home.shared(), Phase::OnFork);
            self.scrub_fork(&dir, &plan.scrub)?;
            db.transition_fork(
                &f.id,
                ForkState::Scrubbing,
                ForkState::Hooking,
                ForkDetail::None,
                None,
            )?;
            if let Err(e) = self.run_steps(&dir, &plan.env, &plan.steps, &op.log) {
                db.transition_fork(
                    &f.id,
                    ForkState::Hooking,
                    ForkState::Broken,
                    ForkDetail::HooksFailed,
                    Some(&e.to_string()),
                )?;
                return Err(e);
            }
            db.transition_fork(
                &f.id,
                ForkState::Hooking,
                ForkState::Ready,
                ForkDetail::HooksOk,
                None,
            )?;
            Ok(db.get_fork(&f.id)?)
        })();
        op.finish(&r);
        r
    }

    /// Run every adapter's health checks in a fork. Returns the step ids that ran.
    pub fn fork_health(&self, repo: &RepoRow, name: &str) -> Result<Vec<String>> {
        let f = self.fork_get(repo, name)?;
        let dir = PathBuf::from(&f.path);
        if !matches!(f.state, ForkState::Ready | ForkState::Broken) || !dir.exists() {
            return Err(ForkError::WrongState {
                name: name.into(),
                state: f.state.to_string(),
                hint: "only Ready or Broken forks can be checked".into(),
            });
        }
        let stack = tine_adapters::resolve(&dir)?;
        let plan = stack.plan(&dir, &self.home.shared(), Phase::Health);
        let log = self.home.op_logs().join(format!("health-{}.log", f.id));
        self.run_steps(&dir, &plan.env, &plan.steps, &log)?;
        Ok(plan.steps.iter().map(|s| s.id.clone()).collect())
    }

    /// Delete: write-ahead trash path, rename into trash, mark Trashed. Returns fork ids to reap.
    pub fn fork_rm(&self, repo: &RepoRow, name: &str) -> Result<String> {
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        let fl = self
            .try_lock(&self.home.fork_lock(&repo.id, name), LockMode::Exclusive)?
            .ok_or_else(|| ForkError::Busy {
                what: format!("fork '{name}'"),
                lock: "fork lock".into(),
            })?;
        let mut db = self.db()?;
        let f = db
            .find_fork(&repo.id, name)?
            .ok_or_else(|| ForkError::ForkNotFound(name.into()))?;
        let store = self.store(repo);
        let trash = match f.state {
            ForkState::Deleting | ForkState::Trashed => f.trash_path.clone().unwrap_or_default(),
            s if s.next_allowed().contains(&ForkState::Deleting) => {
                let t = store
                    .trash_entry(&tine_core::new_id())
                    .to_string_lossy()
                    .into_owned();
                db.transition_fork_with(
                    &f.id,
                    s,
                    ForkState::Deleting,
                    ForkDetail::None,
                    None,
                    Some(&t),
                )?;
                t
            }
            // Owner died mid-create (we hold its lock): fail it first, then delete.
            s if s.next_allowed().contains(&ForkState::Failed) => {
                db.transition_fork(
                    &f.id,
                    s,
                    ForkState::Failed,
                    ForkDetail::Interrupted,
                    Some("removed mid-create"),
                )?;
                let t = store
                    .trash_entry(&tine_core::new_id())
                    .to_string_lossy()
                    .into_owned();
                db.transition_fork_with(
                    &f.id,
                    ForkState::Failed,
                    ForkState::Deleting,
                    ForkDetail::None,
                    None,
                    Some(&t),
                )?;
                t
            }
            s => {
                db.transition_fork(
                    &f.id,
                    s,
                    ForkState::Broken,
                    ForkDetail::FolderDamaged,
                    Some("removed mid-create"),
                )?;
                let t = store
                    .trash_entry(&tine_core::new_id())
                    .to_string_lossy()
                    .into_owned();
                db.transition_fork_with(
                    &f.id,
                    ForkState::Broken,
                    ForkState::Deleting,
                    ForkDetail::None,
                    None,
                    Some(&t),
                )?;
                t
            }
        };
        failpoint("fork.rm.after_db_before_rename");
        self.finish_trash(&f, &trash)?;
        failpoint("fork.rm.after_rename");
        drop(fl);
        Ok(f.id)
    }

    /// Deleting -> (rename final into trash) -> Trashed. Idempotent.
    pub(crate) fn finish_trash(&self, f: &ForkRow, trash: &str) -> Result<()> {
        let mut db = self.db()?;
        let cur = db.get_fork(&f.id)?;
        let final_ = Path::new(&f.path);
        let partial = Path::new(&f.path).with_file_name(format!(".{}.partial", f.name));
        remove_tree(&partial)?;
        if cur.state == ForkState::Deleting {
            if final_.exists() {
                std::fs::create_dir_all(Path::new(trash).parent().unwrap_or(Path::new("/"))).ok();
                std::fs::rename(final_, trash).map_err(io_at(final_))?;
            }
            db.transition_fork(
                &f.id,
                ForkState::Deleting,
                ForkState::Trashed,
                ForkDetail::None,
                None,
            )?;
        }
        Ok(())
    }

    /// Remove a trashed fork's files then its row. Takes gc(shared) + fork(exclusive).
    pub fn reap(&self, fork_id: &str) -> Result<()> {
        let _gc = self.lock(&self.home.gc_lock(), LockMode::Shared, "gc")?;
        let mut db = self.db()?;
        let f = match db.get_fork(fork_id) {
            Ok(f) => f,
            Err(tine_state::StateError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let _fl = self.lock(
            &self.home.fork_lock(&f.repo_id, &f.name),
            LockMode::Exclusive,
            "fork",
        )?;
        if f.state != ForkState::Trashed {
            return Ok(());
        }
        if let Some(t) = &f.trash_path {
            remove_tree(Path::new(t))?;
            if Path::new(t).exists() {
                return Err(ForkError::Io {
                    path: t.into(),
                    source: std::io::Error::other("trash folder still present"),
                });
            }
        }
        db.delete_fork_row(&f.id)?;
        Ok(())
    }

    pub fn fork_get(&self, repo: &RepoRow, name: &str) -> Result<ForkRow> {
        self.db()?
            .find_fork(&repo.id, name)?
            .ok_or_else(|| ForkError::ForkNotFound(name.into()))
    }

    /// List forks, optionally refreshing git status (dirty / ahead / behind the base commit).
    pub fn fork_list(&self, repo: Option<&RepoRow>, refresh_git: bool) -> Result<Vec<ForkRow>> {
        let mut db = self.db()?;
        let forks = db.list_forks(repo.map(|r| r.id.as_str()))?;
        if refresh_git {
            for f in &forks {
                if f.state == ForkState::Ready {
                    if let Ok(b) = db.get_base(&f.base_id) {
                        if let Ok((d, a, be)) =
                            tine_git::at(Path::new(&f.path)).status_vs(&b.commit_sha)
                        {
                            db.set_fork_git(&f.id, d, a, be)?;
                        }
                    }
                }
            }
            return Ok(db.list_forks(repo.map(|r| r.id.as_str()))?);
        }
        Ok(forks)
    }

    /// Identify the fork containing `dir` from its manifest.
    pub fn whoami(&self, dir: &Path) -> Result<ForkInfo> {
        let mut cur = Some(dir);
        while let Some(d) = cur {
            let m = d.join(".tine/fork.json");
            if m.is_file() {
                let s = std::fs::read_to_string(&m).map_err(io_at(&m))?;
                let man: Manifest = serde_json::from_str(&s).map_err(|e| ForkError::Io {
                    path: m.clone(),
                    source: e.into(),
                })?;
                return Ok(ForkInfo {
                    name: man.name.unwrap_or_default(),
                    fork_id: man.id,
                    repo_id: man.repo_id,
                    repo_path: man.repo_path,
                    base_id: man.base_id.unwrap_or_default(),
                    commit: man.commit,
                    branch: man.branch.unwrap_or_default(),
                    path: d.to_path_buf(),
                });
            }
            cur = d.parent();
        }
        Err(ForkError::NotAFork(dir.into()))
    }

    /// In the main repo: fetch the fork's branch (`tine/<name>`) so it can be merged.
    pub fn pull(&self, repo: &RepoRow, name: &str) -> Result<String> {
        let f = self.fork_get(repo, name)?;
        let b = format!("{}:{}", f.branch, f.branch);
        tine_git::at(Path::new(&repo.path)).run(&["fetch", "--quiet", &f.path, &b])?;
        Ok(f.branch)
    }
}
